---
"sigiro": patch
---

Profiles forwarded by an OpenTelemetry Collector keep their service name and resource attributes. The Collector writes a profile's resource attributes through the dictionary's string table (`key_strindex`, `string_value_strindex`), which sigiro did not read, so every such profile was stored as `unknown_service` with empty attribute keys.
