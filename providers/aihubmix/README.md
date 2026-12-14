# `provider-aihubmix`（AIHubMix）

这是 ZenPie 的模型供应商插件（`slot = "provider"`，`activation = "lazy"`，见 [plugin.toml](plugin.toml)），用于接入 AIHubMix 聚合网关（`aihubmix.com`）。

## 怎么配置与拿 Key

在 <https://console.aihubmix.com/token> 创建令牌后填入设置页即可。

- 支持接口：`/v1/chat/completions`、`/v1/messages`、`/v1/messages/count_tokens`、`/v1/embeddings` 与 `/v1/models`。
