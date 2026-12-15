---
"sigiro": minor
---

`sigiro search` and the MCP tool `search_agent_logs` find past coding-agent work by its words: they search the prompts, replies and tool calls sigiro keeps of pi and Claude Code sessions for several terms at once, rank the fields by how many and how rare the matched terms are, and return snippets with each hit's session and working directory. The search is one read-only `/v1/query` query, with no index to build.
