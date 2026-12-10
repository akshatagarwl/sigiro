//! Named points where a test makes sigiro fail on purpose.
//!
//! Built only with the `failpoints` feature; without it every
//! `fail::fail_point!` in the code compiles to nothing. A point is set from
//! the `FAILPOINTS` environment variable in the `fail` crate's syntax, for
//! example `ingest.after_commit=3*off->return(kill)`: pass three times, then
//! act on every later hit. Two actions exist:
//!
//! * `return(kill)` ends the process with SIGKILL at that point, as a crash or
//!   a power cut would, with no unwinding and no flush.
//! * `return` fails the operation with an error, so the code's own failure
//!   handling runs.
//!
//! `scripts/replay-diff.sh` uses these to crash a server inside a commit and
//! check that a replayed request stream still stores the same rows.

/// Read `FAILPOINTS`. The returned guard keeps the points set; hold it for the
/// life of the process.
pub fn setup() -> fail::FailScenario<'static> {
    fail::FailScenario::setup()
}

/// Act on a hit of the point `name`: kill the process when `action` is
/// `kill`, otherwise return the error the operation fails with.
pub(crate) fn act(name: &str, action: Option<&str>) -> anyhow::Error {
    if action == Some("kill") {
        eprintln!("[failpoint] {name}: killing the process");
        // SAFETY: `kill` and `getpid` take no pointers; sending SIGKILL to this
        // process ends it here.
        unsafe { libc::kill(libc::getpid(), libc::SIGKILL) };
        std::thread::sleep(std::time::Duration::from_secs(60));
    }
    anyhow::anyhow!("failpoint {name}")
}
