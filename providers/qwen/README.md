# Alibaba Qwen (`provider-qwen`)

这是 ZenPie 的模型供应商插件（`slot = "provider"`，`activation = "lazy"`，见 [`plugin.toml`](plugin.toml)）。它接阿里云百炼 DashScope 和 Qwen Token Plan，国内和国际都有渠道。

## 怎么拿 Key

在阿里云百炼控制台拿到对应渠道的 API Key，放进对应渠道的 KeyPool。Key 不能为空，也不能带空白或控制字符。五个渠道的清单和各自的主机见 [`src/lib.rs`](src/lib.rs) 的 `PROVIDERS`。

## 用量信息

这家不提供用量接口，插件查不到用量时会如实说 `unsupported`。

## 限制与原因

- Token Plan 在上游返回空目录时，会改用内置的种子目录展示模型。这份目录在 [`src/catalog.rs`](src/catalog.rs)。
- 视频下载先解析到 DashScope 官方 OSS，结果主机只用于下载生成文件，下载时不发 API Key。这些主机声明在 [`plugin.toml`](plugin.toml) 的 `http_allow_hosts`。
- 网关路径对应的上游地址、支持的协议和媒体路由见 [`src/lib.rs`](src/lib.rs) 和 [`src/media.rs`](src/media.rs)。
