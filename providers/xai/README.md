# xAI Grok (`provider-xai`)

xAI Grok 官方模型供应商插件（`slot = "provider"`，`cardinality = "multi"`，`activation = "lazy"`），在 `zenpie` 中运行（插件 ABI 1.0）。

## Capabilities

- `list-providers`：导出 `xai`，支持协议 `openai`、`openai_responses`、`anthropic`，鉴权 `api_key`，声明 `quota_supported: false`。
- `call`：支持对话/透传零拷贝句柄直通与 Grok Imagine 规范媒体路由：
  - `POST /v1/chat/completions` → `https://api.x.ai/v1/chat/completions`
  - `POST /v1/responses` → `https://api.x.ai/v1/responses`
  - `POST /v1/embeddings` → `https://api.x.ai/v1/embeddings`
  - `POST /v1/messages` → `https://api.x.ai/v1/messages`（自动使用 `x-api-key` 与 `anthropic-version`）
  - `POST /v1/images/generations` / `/v1/images/edits` → Grok Imagine 生图 / 编辑
  - `POST /v1/videos` → `https://api.x.ai/v1/videos/generations`，`GET /v1/videos/{id}` 与 `GET /v1/videos/{id}/content`（零拷贝 `BodyHandle` 流式下载）
- `models`：实时调用 `GET https://api.x.ai/v1/models`，为对话模型补充 `web_search` 元数据（`protocols: ["openai_responses"]`、`with_function_tools: true`、`quirks: ["omit_include_sources"]`），为 `grok-imagine-image*` / `grok-imagine-video*` 标注纯媒体协议（`images` / `videos`），支持可选模型白名单。
- **视频 CDN 下载不带 Key**：`vidgen.x.ai` 是 Grok Imagine 视频官方 CDN 下载域名，`GET /v1/videos/{id}/content` 从该域名流式下载时不携带 API Key（见 `plugin.toml` 的 `http_allow_hosts`）。
- `quota`：返回 `unsupported`（xAI 不提供 API 余额查询接口）。
- `ui-decl`：`form_settings` 声明式设置页，提供密钥配置、模型白名单与 `test_connection` 连接测试。
