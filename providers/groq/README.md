# Groq (`provider-groq`)

Groq 模型供应商插件（`slot = "provider"`，`cardinality = "multi"`，`activation = "lazy"`），在 `zenpie` 中运行（插件 ABI 1.0）。

## Capabilities

- `list-providers`：导出 `groq`，支持协议 `openai`、`openai_responses`，鉴权 `api_key`，声明 `quota_supported: false`。
- `call`：零拷贝句柄直通（仅支持 `POST`），支持：
  - `/v1/chat/completions` → `https://api.groq.com/openai/v1/chat/completions`
  - `/v1/responses` → `https://api.groq.com/openai/v1/responses`
- `models`：实时调用 `GET https://api.groq.com/openai/v1/models`，过滤纯语音 / TTS 模型并提取上下文与输出上限，支持可选模型白名单。
- `quota`：返回 `unsupported`（Groq 不提供 API 余额查询接口）。
- `ui-decl`：`form_settings` 声明式设置页，提供密钥配置、模型白名单与 `test_connection` 连接测试。
