---
"sigiro": patch
---

A project's writer going idle no longer runs a full DuckLake checkpoint on its way out. Requests that arrived meanwhile used to wait for it, once for six minutes. It now writes inlined rows out and merges files for at most 10 seconds, and the full checkpoint runs on its schedule even when writers keep going idle and restarting.
