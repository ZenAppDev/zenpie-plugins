# Media Generation Tools (`tools-media-gen`)

`tools-media-gen` is a ZenPie `tools` slot plugin with `cardinality = "multi"` and lazy activation. It runs inside `zenpie` and registers image and video generation as MCP tools (`generate_image`, `generate_video`, and `generation_result`) through the `tools` slot contract. It holds no provider keys of its own. Every generation is sent through a configured `provider` slot plugin, so key pools, failover, and request tracing work exactly as they do for ordinary model calls.

## How to use

Configure at least one provider plugin that supports image or video generation, then call `generate_image` or `generate_video` from an MCP client with a prompt and, optionally, a model name and reference images. You can name a model by its full id, by the provider's upstream model name, by suffix, or by bare model name. When a provider has no `/v1/images/*` endpoint, the plugin falls back to multimodal chat endpoints (`:generateContent` or `/v1/chat/completions`) for providers that support them. Video jobs that take longer than one call return a pending id. Call `generation_result` with that id to collect the finished result.

Generated images come back as MCP `image` content blocks when they fit the inline limit, and larger images are cached by the host and handed back through `_meta["zenpie/media_blobs"]` instead. Videos are not held in Wasm memory at all: the host receives the upstream stream through `_meta["zenpie/video_stream"]` and serves the client a signed download URL. Each call also attaches `_meta["zenpie/telemetry"]` with the provider plugin, provider id, actual and upstream model, protocol, upstream status, and token counts when the provider reports them. That telemetry is stripped before the result reaches MCP clients, so clients only see the generated media.

## Limitations

- One call waits at most a bounded time before returning a pending result instead of blocking the MCP client. The wait budget, poll interval, and inline size limit are defined in [`src/lib.rs`](src/lib.rs) as `WAIT_BUDGET_MS`, `POLL_INTERVAL_MS`, and `MAX_INLINE_IMAGE_BYTES`.
- The plugin has no network hosts of its own. If no supported provider is configured, generation fails with a clear error rather than silently using another endpoint.
- Model matching depends on the models the host reports as available. A name that matches no available model is rejected instead of being guessed.
