#!/usr/bin/env bash
# Run scripts/replay-diff.sh once per fault scenario against one sigiro binary
# built with `--features failpoints`, and print one line per scenario: whether
# the stored rows still match a clean replay, and how often the fault fired.
#
# Usage: scripts/replay-faults.sh <cassette.jsonl> <sigiro> [out-dir] [scenario-name-regex]
# Exit 0 when every scenario matches. Each scenario's dumps and server log stay
# in out-dir/<name>.
#
# panic-at-writer-exit fails today: a writer thread that panics after it
# stopped taking requests drops the project's writer connection, every later
# request gets a 500 and /health still answers ready.
set -uo pipefail
cd "$(dirname "$0")/.."
cassette=${1:?usage: replay-faults.sh <cassette.jsonl> <sigiro> [out-dir] [scenario-name-regex]}
bin=${2:?missing sigiro binary}
out=${3:-$(mktemp -d)}
only=${4:-.}

# name | clients | environment for replay-diff.sh
scenarios='
clients                 |8|
kill-after-commit       |8|REPLAY_FAILPOINTS=ingest.after_commit=3*off->return(kill)
kill-before-commit      |8|REPLAY_FAILPOINTS=ingest.before_commit=3*off->return(kill)
kill-before-begin       |8|REPLAY_FAILPOINTS=ingest.before_begin=3*off->return(kill)
error-before-commit     |8|REPLAY_FAILPOINTS=ingest.before_commit=20%return
error-after-commit      |8|REPLAY_FAILPOINTS=ingest.after_commit=20%return
kill-before-checkpoint  |4|SIGIRO_CHECKPOINT_INTERVAL_SECS=1 REPLAY_FAILPOINTS=checkpoint.before=return(kill)
kill-after-checkpoint   |4|SIGIRO_CHECKPOINT_INTERVAL_SECS=1 REPLAY_FAILPOINTS=checkpoint.after=return(kill)
error-in-checkpoint     |4|SIGIRO_CHECKPOINT_INTERVAL_SECS=1 REPLAY_FAILPOINTS=checkpoint.before=return
kill-after-flush        |4|SIGIRO_CHECKPOINT_INTERVAL_SECS=1 REPLAY_FAILPOINTS=checkpoint.before=return;maintenance.after_flush=return(kill)
kill-after-merge        |4|SIGIRO_CHECKPOINT_INTERVAL_SECS=1 REPLAY_FAILPOINTS=checkpoint.before=return;maintenance.after_merge=return(kill)
error-in-maintenance    |4|SIGIRO_CHECKPOINT_INTERVAL_SECS=1 REPLAY_FAILPOINTS=checkpoint.before=return;maintenance.after_flush=50%return;maintenance.after_merge=50%return
slow-writer-exit        |8|REPLAY_FAILPOINTS=writer.idle_ms=return(1);writer.exit.closed=sleep(30);writer.exit.before_return=sleep(30)
kill-at-writer-exit     |4|REPLAY_FAILPOINTS=writer.idle_ms=return(1);writer.exit.closed=2*off->return(kill)
kill-before-conn-return |4|REPLAY_FAILPOINTS=writer.idle_ms=return(1);writer.exit.before_return=2*off->return(kill)
kill-after-conn-return  |4|REPLAY_FAILPOINTS=writer.idle_ms=return(1);writer.exit.after_return=2*off->return(kill)
panic-at-writer-exit    |4|REPLAY_FAILPOINTS=writer.idle_ms=return(1);writer.exit.before_return=2*off->1*panic->off
'

status=0
mkdir -p "$out"
set -f
count() {
  local n
  n=$(grep -c "$1" "$2" 2>/dev/null)
  echo "${n:-0}"
}
printf '%-24s %-6s %s\n' scenario rows "resent / restarts / failpoint kills / failpoint errors logged / panics"
while IFS='|' read -r name clients env; do
  name=${name// /}
  [ -n "$name" ] && grep -Eq "$only" <<< "$name" || continue
  dir="$out/$name"
  # shellcheck disable=SC2086
  if env REPLAY_CLIENTS="$clients" $env scripts/replay-diff.sh "$cassette" "$bin" "$bin" "$dir" > "$dir.log" 2>&1; then
    verdict=same
  else
    verdict=DIFF
    grep -q '^DIFF' "$dir.log" || verdict=FAIL
    status=1
  fi
  log="$dir/b/serve.log"
  printf '%-24s %-6s %s / %s / %s / %s / %s\n' "$name" "$verdict" \
    "$(count '' "$dir/b/retries")" "$(($(count '' "$dir/b/starts") - 2))" \
    "$(count '^\[failpoint\]' "$log")" "$(count 'failpoint [a-z]' "$log")" "$(count '^\[panic\]' "$log")"
done <<< "$scenarios"
echo "logs: $out"
exit $status
