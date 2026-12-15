---
"sigiro": minor
---

Coding-agent sessions are stored live: each model response and finished tool call reaches sigiro within about a minute, while the run is still going, instead of when the run ends (the next prompt, or 10 minutes idle). `sigiro search` and `search_agent_logs` find a running session's work, with its session id and working directory. The run's root span still arrives when the run finishes. Each span is sent once; spans already sent of runs still going are kept in `<data dir>/agent-logs/sent-spans.tsv`.
