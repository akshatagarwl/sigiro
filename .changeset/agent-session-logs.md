---
"sigiro": minor
---

`sigiro serve` shows what your coding agents did with nothing to set up: it reads pi and Claude Code session logs in place every minute and stores each finished run as a trace in the `default` project, with model calls, tool calls, token counts and harness errors. Prompts, responses and tool arguments stay in the logs. `SIGIRO_AGENT_LOGS=off` turns it off.
