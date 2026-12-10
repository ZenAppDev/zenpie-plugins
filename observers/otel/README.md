# OpenTelemetry Exporter (`observer-otel`)

Official pure-Wasm ZenPie `observer` plugin that batches gateway telemetry events (`request.completed`, `request.failed`, `mcp.tool_called`, `keypool.outcome`, `plugin.lifecycle`) and exports standard **OTLP/HTTP JSON** traces (`/v1/traces`) and metrics (`/v1/metrics`) via host `http_send`.

## Capabilities

- **Standards-compliant OTLP/HTTP JSON**: works with OpenTelemetry Collector, Grafana Tempo/Alloy, Jaeger, Phoenix, and Langfuse OTLP endpoints.
- **GenAI semantic attributes**: maps `gen_ai.request.model`, `gen_ai.usage.input_tokens`, `gen_ai.usage.output_tokens`, `zenpie.agent_id`, `zenpie.surface`, `zenpie.zone`, and HTTP status codes.
- **Bounded local buffering**: buffers events in plugin `storage`, flushes automatically at `batch_size` and on host `observer#flush`, with drop-oldest protection when `max_queue_size` is reached.
- **Declarative UI (`zenpie-decl 1.1`)**: typed `ConfigSchema`, live `StatusView`, and actions (`flush_now`, `test_export`, `clear_queue`).

## Installation

Install from **Plugin Marketplace** in ZenPie Desktop or via CLI:

```bash
zenpie plugins install observer-otel
```
