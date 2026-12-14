# `provider-voyage`（Voyage AI）

这是 ZenPie 的模型供应商插件（`slot = "provider"`，`activation = "lazy"`，见 [plugin.toml](plugin.toml)），用于接入 Voyage AI（`api.voyageai.com`）的专用向量嵌入（`/v1/embeddings`）与文档重排（`/v1/rerank`）接口。

## 怎么配置与拿 Key

在 <https://dashboard.voyageai.com/organization/api-keys> 获取 `pa-...` 密钥后填入设置页即可。

- 嵌入模型：`voyage-4-large`、`voyage-4`、`voyage-4-lite`、`voyage-code-4`、`voyage-finance-2`、`voyage-law-2`、`voyage-3-large`、`voyage-3.5`、`voyage-3.5-lite`、`voyage-code-3`、`voyage-code-2`。
- 重排模型：`rerank-3`、`rerank-3-lite`、`rerank-2.5`、`rerank-2.5-lite`。
- Voyage AI 不提供 `/v1/models` 枚举接口，插件直接返回官方内置模型清单，并支持 `models` 白名单过滤。
