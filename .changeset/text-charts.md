---
"sigiro": minor
---

Queries can draw text charts with the textplot extension, compiled in with its telemetry removed: `tp_bar`, `tp_sparkline`, `tp_sparkline_agg` and `tp_density`, so an answer over `/v1/query` or `sigiro mcp` can carry a chart, for example `SELECT tp_sparkline_agg(duration ORDER BY timestamp) FROM sigiro_spans`.
