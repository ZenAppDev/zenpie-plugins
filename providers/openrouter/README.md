# OpenRouter (`provider-openrouter`)

这是 ZenPie 的模型供应商插件（`slot = "provider"`，`activation = "lazy"`，见 [`plugin.toml`](plugin.toml)）。它连接 OpenRouter 官方网关（`openrouter.ai`），用一把 Key 调用多家上游模型。

## 怎么拿 Key

在 [openrouter.ai/keys](https://openrouter.ai/keys) 创建 API Key（`sk-or-...`）并加入 KeyPool。Key 不能为空，且不能包含空白或控制字符。

## 用量信息

可以查询美元 Credits 余额与累计用量；如果当前 Key 设置了额度上限，也会显示对应限额窗口（如日限额）。解析规则见 [`src/lib.rs`](src/lib.rs)。

## 限制与原因

- 支持 OpenAI Chat Completions、OpenAI Responses、Anthropic Messages、Embeddings、Rerank 与 SystemOne 透传，并自动补全思考强度元数据。
- 支持可选设置项：`app_name`、`site_url`、`free_only`（仅展示免费模型）以及 `models` 模型白名单，定义在 [`src/lib.rs`](src/lib.rs)。
