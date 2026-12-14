# `provider-fireworks`（Fireworks AI / Fireworks Nexus）

这是 ZenPie 的模型供应商插件（`slot = "provider"`，`activation = "lazy"`，见 [plugin.toml](plugin.toml)），支持 Fireworks 平台两个独立渠道：

- `fireworks`（按量付费）：`https://api.fireworks.ai/inference/v1`（OpenAI Chat / Embeddings + 动态 `/models`）。
- `fireworks-nexus`（Fireworks Nexus 套餐）：`https://api.fireworks.ai/inference/v1`（Chat / Responses）与 `https://api.fireworks.ai/inference`（Anthropic Messages），内置 `auto` 路由模型（1M 上下文、128K 输出、支持图像输入）。

## 怎么配置与拿 Key

- Fireworks 按量付费：<https://app.fireworks.ai/settings/users/api-keys>
- Fireworks Nexus：<https://nexus.fireworks.ai/settings/api-keys>
