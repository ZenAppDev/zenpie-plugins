# DeepSeek (`provider-deepseek`)

这是 ZenPie 的模型供应商插件（`slot = "provider"`，`activation = "lazy"`，见 [`plugin.toml`](plugin.toml)）。它连接 DeepSeek 官方服务（`api.deepseek.com`）。

## 怎么拿 Key

在 [platform.deepseek.com](https://platform.deepseek.com) 创建 API Key，放进 DeepSeek 对应的 KeyPool 即可使用。

## 用量信息

可以查询账户总余额（使用同一把推理 API Key 查询，无需单独配置管理密钥），没有滚动时间窗口。

## 限制与原因

- 支持 OpenAI Chat Completions、Anthropic Messages 与常见透传路径；网关路径与上游地址映射定义在 [`src/lib.rs`](src/lib.rs)。
- 可在插件设置中通过 `models` 配置可选模型白名单。
