---
"sigiro": patch
---

Redaction now takes out tokens that are bare UUIDs where their context marks them: a name ending in `token` given a UUID (`--infra-token <uuid>`, `--set infraToken=<uuid>`, `token=<uuid>` in a log line), a shell default (`${token_eu:-<uuid>}`), a UUID called a token in prose, a UUID as the index of an Elasticsearch API call (`/<uuid>/_bulk`) or after `/infra/`, `/apps/` or `/appstatus/` in a path, and `Authorization: apiKey <uuid>`. A UUID anywhere else, such as a session or trace id, is kept.
