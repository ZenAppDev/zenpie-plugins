# OpenTelemetry Exporter (`observer-otel`)

`observer-otel` is a ZenPie `observer` slot plugin with `cardinality = "multi"` and lazy activation. It runs inside `zenpie` and batches gateway telemetry events (completed and failed requests, MCP tool calls, keypool outcomes, and plugin lifecycle events) and exports them as OTLP/HTTP JSON (`/v1/traces` and `/v1/metrics`) to a collector you configure. Use it when you want model-call latency, token usage, and traces in an external observability backend such as Grafana, Jaeger, Tempo, or Langfuse.

## How to use

Set the OTLP endpoint root address in the settings page. The plugin appends `/v1/traces` and `/v1/metrics` itself. You can also set whether traces and metrics are exported, the service name, extra resource attributes, the batch size that triggers a flush, how many events to buffer locally, and the export timeout. The available settings and their ranges are defined in [`src/lib.rs`](src/lib.rs).

Events are buffered in plugin storage. The plugin flushes automatically when the batch size is reached and when the host asks it to flush. If the buffer fills up, the oldest events are dropped so memory and storage stay bounded. If you configure an auth header, the token comes from an encrypted KeyPool entry named `observer-otel-auth`. The endpoint's hostname is authorized at runtime through the settings field, so nothing is sent anywhere until you set an endpoint.

## Limitations

- Export is best-effort. Dropped events are not retried, and a collector that is down simply loses the batch. Check the exporter status on the settings page after a collector outage.
- Only the events listed above are exported, with the attributes the plugin maps for them (such as model, input and output tokens, agent, surface, and zone). Other request data, including prompts and replies, is not sent.

The action names for flushing, testing an export, and clearing the queue are defined in [`src/lib.rs`](src/lib.rs).
