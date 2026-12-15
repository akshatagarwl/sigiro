---
"sigiro": patch
---

OTLP over gRPC accepts gzip and zstd. The OpenTelemetry Collector's `otlp` exporter compresses with gzip by default, and sigiro refused every such export with `Unimplemented: Content is compressed with gzip which isn't supported`, for traces, logs, metrics and profiles alike.
