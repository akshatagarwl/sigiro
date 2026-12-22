---
"sigiro": minor
---

`sigiro serve` now answers MCP itself, over streamable HTTP at `/mcp` on its HTTP port, with the same tools as before (`list_services`, `describe_service`, `run_query`, `search_agent_logs` and the built-in docs). The tools run in the server that answers them, so they always match its version, and agents no longer start a `sigiro mcp` process per session. **Breaking:** the stdio command `sigiro mcp` was removed and now only says where to connect. Register the URL instead, for example `claude mcp add --transport http sigiro http://localhost:9999/mcp` or `pi mcp add sigiro --url http://localhost:9999/mcp`. Without authentication, `/mcp` accepts only a loopback `Host`, against DNS rebinding; with authentication, each tool checks its own OAuth scope. `SIGIRO_DOCS_MCP_URL` is gone: the docs tools answer from the docs built into the binary.
