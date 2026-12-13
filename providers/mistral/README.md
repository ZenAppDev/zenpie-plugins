# Mistral AI (`provider-mistral`)

这是 ZenPie 的模型供应商插件（`slot = "provider"`，`activation = "lazy"`，见 [plugin.toml](plugin.toml)）。它接的是 Mistral AI 的官方服务（`api.mistral.ai`）。

## 怎么拿 Key

在 [Mistral AI 控制台](https://console.mistral.ai) 创建 API Key，把它加进 Mistral 的 KeyPool，就能用。

## 用量信息

Mistral AI 不通过 API 提供账户用量查询，这个插件也查不到。要看用量请到 [console.mistral.ai](https://console.mistral.ai) 查看。

## 限制与原因

- 网关路径和上游地址的对应关系、模型目录的拉取方式都定义在 [src/lib.rs](src/lib.rs)。
