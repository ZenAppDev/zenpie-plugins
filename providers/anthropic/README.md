# Anthropic (`provider-anthropic`)

这是 ZenPie 的模型供应商插件（`slot = "provider"`，`activation = "lazy"`，见 [plugin.toml](plugin.toml)）。它只连接 Anthropic 官方服务（`api.anthropic.com`），调用 Claude 模型。

## 怎么拿 Key

在 [Anthropic 控制台](https://console.anthropic.com/settings/keys) 创建以 `sk-ant-` 开头的 API Key，加进 Anthropic 的 KeyPool 就能用。Key 不能为空，也不能带空白或控制字符。

设置里可选填模型白名单 `models`，留空表示展示上游返回的全部模型。

## 用量信息

Anthropic 不通过 API 提供账户余额或配额查询，插件会返回 `unsupported`。要看用量请前往 Anthropic 控制台。

## 限制与原因

- 如果客户端请求里没有带 `anthropic-version`，插件会自动补默认值 `2023-06-01`（Anthropic Messages API 当前稳定版本）；客户端自己带了就原样保留。`anthropic-beta` 和 `User-Agent` 会原样透传，避免影响 Claude Code 等客户端的 Beta 功能。
- 网关路径与上游地址的对应关系、模型目录拉取与能力推断定义在 [src/lib.rs](src/lib.rs)。
