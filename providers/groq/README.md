# Groq (`provider-groq`)

这是 ZenPie 的模型供应商插件（`slot = "provider"`，`activation = "lazy"`，见 [plugin.toml](plugin.toml)）。它接的是 Groq 的官方推理服务（`api.groq.com`）。

## 怎么拿 Key

在 [Groq 控制台](https://console.groq.com) 创建 API Key。Groq 的 Key 以 `gsk_` 开头，把它加进 Groq 的 KeyPool 就能用。

## 用量信息

Groq 不通过 API 提供账户用量查询，这个插件也查不到。要看用量请到 [console.groq.com](https://console.groq.com) 查看。

## 限制与原因

- 网关路径和上游地址的对应关系、模型目录的拉取方式都定义在 [src/lib.rs](src/lib.rs)。
