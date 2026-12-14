# `provider-nebius`（Nebius Token Factory）

这是 ZenPie 的模型供应商插件（`slot = "provider"`，`activation = "lazy"`，见 [plugin.toml](plugin.toml)），用于接入 Nebius Token Factory（原 Nebius AI Studio，`api.tokenfactory.nebius.com`）。

## 怎么配置与拿 Key

在 <https://tokenfactory.nebius.com/project/api-keys> 创建 API Key 后填入设置页即可。

- 支持接口：`/v1/chat/completions`、`/v1/embeddings` 与 `/v1/models`。
