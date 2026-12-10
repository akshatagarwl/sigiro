---
"sigiro": minor
---

Redesign the trace waterfall with nested span activity, recorded GenAI metrics, accessible keyboard navigation, and a floating inspector that becomes a mobile bottom sheet. Add an authenticated tenant-scoped trace SSE endpoint and explicit follow/pause/reconnect states. Show Live only for a connected stream whose producer reported running, and Done only after an explicit completion checkpoint; existing OTLP traces remain supported without inferred lifecycle or estimated pricing.
