# `provider-together`（Together AI）

这是 ZenPie 的模型供应商插件（`slot = "provider"`，`activation = "lazy"`，见 [plugin.toml](plugin.toml)），用于接入 Together AI（`api.together.xyz`）。

## 怎么配置与拿 Key

在 <https://api.together.ai/settings/api-keys> 创建 API Key 后填入设置页即可。

- 推理接口：`/v1/chat/completions`、`/v1/embeddings`、`/v1/rerank`
- 模型列表：`GET https://api.together.xyz/v1/models`（自动兼容顶层 JSON 数组与 `{data: [...]}` 两种返回格式）
- 用量查询：Together AI 未开放统一余额查询端点，`quota` 返回 `unsupported`。
