---
"sigiro": patch
---

Writes no longer fail with `writer already owned by a writer thread` while a project's writer finishes a slow checkpoint before going idle. When a client gave up waiting, the next request opened a second writer while the first still held the connection. Requests now wait for the old writer to finish instead.
