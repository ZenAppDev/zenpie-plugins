# Vercel AI Gateway (`provider-vercel`)

Vercel AI Gateway 供应商插件（`slot = "provider"`，`cardinality = "multi"`，`activation = "lazy"`），在 `zenpie` 中运行（插件 ABI 1.0）。

## Capabilities

- `list-providers`：导出 `vercel`，支持协议 `openai`、`openai_responses`、`anthropic`，鉴权 `api_key`，声明 `quota_supported: true`。
- `call`：零拷贝句柄直通（仅支持 `POST`），支持：
  - `/v1/chat/completions` → `https://ai-gateway.vercel.sh/v1/chat/completions`
  - `/v1/responses` → `https://ai-gateway.vercel.sh/v1/responses`
  - `/v1/embeddings` → `https://ai-gateway.vercel.sh/v1/embeddings`
  - `/v1/messages` → `https://ai-gateway.vercel.sh/v1/messages`（使用 `x-api-key` 与 `anthropic-version`）
  - `/v1/systemone` → `https://ai-gateway.vercel.sh/v1/decisions`
- `models`：实时调用 `GET https://ai-gateway.vercel.sh/v1/models`，自动识别对话、Embeddings 与 Decisions/SystemOne 模型，解析上下文与价格元数据，支持可选模型白名单。
- `quota`：实时调用 `GET https://ai-gateway.vercel.sh/v1/credits`，返回归一化 `ProviderQuotaSnapshot`（`balance` 为 `USD` `$` 数值；若存在 `token_pass.{remaining, resets_at}`，映射为 `Token Pass` 附属 `aside` 窗口）。
- `ui-decl`：`form_settings` 声明式设置页，提供密钥配置、模型白名单与 `test_connection` 连接测试。
