---
"sigiro": patch
---

The NixOS and home-manager modules now set `SIGIRO_ENDPOINT` for login shells, so `sigiro status`, `sigiro healthcheck`, `sigiro mcp` and agents reach the service on its configured port and address. Before, they tried `http://localhost:9999` (or sigiro.com after `sigiro auth login`) and missed a service on any other port. Open a new shell after switching.
