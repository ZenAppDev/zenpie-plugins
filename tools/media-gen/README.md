# tools-media-gen

Official ZenPie `tools` plugin reflecting image & video generation into `/mcp` via the standard `Slot::Tools` contract.

- **Tools (Magpie-aligned hybrid sync/async design)**:
  - `generate_image`: text-to-image and reference-image editing (`prompt`, `model`, `size`, `n`, `reference_images`, `quality`, `complexity`, `background`, `resolution`). Supports matching by full id, `upstream_model`, suffix, or bare model name (e.g. `google/gemini-nano-banana-3` or `gemini-nano-banana-3`), automatic multimodal fallback (`:generateContent` / `/v1/chat/completions`) when a provider lacks `/v1/images/*`, and extracting OpenAI/Gemini multimodal image payloads.
  - `generate_video`: text-to-video and image-to-video generation (`prompt`, `model`, `seconds`, `size`, `image`, `reference_images`).
  - `generation_result`: poll a pending generation job by `id` (stateless `vid_<provider>.<upstream_id>.<started>` IDs, `<= 20s` per call, `5s` poll interval).
- **Zero duplicated credentials**: Delegates all upstream calls to configured `Slot::Provider` plugins (`use_slots = ["provider"]`), inheriting KeyPools, failover, and request traces.
- **Zero video bytes in Wasm memory**: Emits `_meta["zenpie/media_blobs"]` for generated images (host caches & inlines `<= 5 MiB`) and `_meta["zenpie/video_stream"]` for videos (host serves signed streaming download URL).
- **Structured execution telemetry**: Attaches `_meta["zenpie/telemetry"]` (`provider_plugin_id`, `provider_id`, `actual_model`, `upstream_model`, `served_model`, `protocol`, `upstream_status`, `stop_reason`, and optional `input_tokens`/`output_tokens`) on every post-resolve `generate_image`, `generate_video`, and `generation_result` outcome (success, pending, and upstream failures) for gateway request tracing; stripped before returning to MCP clients.
