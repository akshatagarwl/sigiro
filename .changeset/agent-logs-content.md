---
"sigiro": minor
---

Coding-agent traces now keep the conversation and tool calls with Atuin Threads' defaults: prompts, replies and each tool call's input and output, redacted with Atuin's credential patterns (a secret becomes `****`) and held to 64 KiB each, with less kept of calls that touch credentials. Reasoning and system prompts are not kept. The text stays on this server. `SIGIRO_AGENT_LOGS_CONTENT=off` keeps metadata only, as before.
