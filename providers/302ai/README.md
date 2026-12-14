# `provider-302ai`（302.AI）

这是 ZenPie 的模型供应商插件（`slot = "provider"`，`activation = "lazy"`，见 [plugin.toml](plugin.toml)），用于接入 302.AI 聚合网关（`api.302.ai`）。

## 怎么配置与拿 Key

在 <https://302.ai/api-keys/list> 创建 API Key 后填入设置页即可。

- 支持接口：`/v1/chat/completions`、`/v1/messages`、`/v1/messages/count_tokens`、`/v1/embeddings`、`/v1/rerank` 与 `/v1/models`。
