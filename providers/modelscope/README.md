# `provider-modelscope`（魔搭 ModelScope）

这是 ZenPie 的模型供应商插件（`slot = "provider"`，`activation = "lazy"`，见 [plugin.toml](plugin.toml)），用于接入魔搭社区 API-Inference（`api-inference.modelscope.cn`）。

## 怎么配置与拿 Key

在 <https://modelscope.cn/my/myaccesstoken> 获取 ModelScope Access Token 后填入设置页即可（区别于阿里云百炼 DashScope）。

- 支持接口：`/v1/chat/completions`、`/v1/responses`、`/v1/embeddings` 与 `/v1/models`。
