---
"sigiro": minor
---

Agent transcripts are now also redacted with Kingfisher's 524 secret rules (MongoDB, Apache-2.0), after Atuin's patterns. They catch tokens Atuin's patterns miss, such as a value after `X-API-Token=` or `infraToken:`, and they keep Kingfisher's filters for placeholders and words, so ordinary text and image tags stay readable.
