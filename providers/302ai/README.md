# `provider-302ai`（302.AI）

这是 ZenPie 的模型供应商插件（`slot = "provider"`，`version = "0.0.3"`，`activation = "lazy"`，见 [plugin.toml](plugin.toml)），用于接入 302.AI 聚合网关（`api.302.ai`）。

## 怎么配置与拿 Key

在 <https://302.ai/api-keys/list> 创建 API Key 后填入设置页即可。

- 支持协议：`openai`（OpenAI Chat）、`openai_responses`（OpenAI Responses）、`anthropic`（Anthropic Messages）与 `gemini`（Google Gemini 原生协议）。
- 支持接口：
  - OpenAI 兼容：`/v1/chat/completions`、`/v1/responses`、`/v1/embeddings`、`/v1/rerank`、`/v1/models`（`Authorization: Bearer` 鉴权）；
  - Anthropic 兼容：`/v1/messages`、`/v1/messages/count_tokens`（`x-api-key` + `anthropic-version` 鉴权）；
  - Google Gemini 原生：`/v1beta/models/{model}:generateContent`、`:streamGenerateContent?alt=sse`、`:countTokens`、`:embedContent` 等（转发至 `https://api.302.ai/v1beta/models/...`，使用 `x-goog-api-key` 鉴权）。
