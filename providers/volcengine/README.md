# Volcengine Ark (`provider-volcengine`)

这是 ZenPie 的模型供应商插件（`slot = "provider"`，`activation = "lazy"`，见 [`plugin.toml`](plugin.toml)）。它接火山引擎方舟一家服务，导出 Coding Plan、Agent Plan 和按量付费三个渠道。

## 怎么拿 Key

在方舟控制台拿到对应渠道的 API Key，放进这个渠道的 KeyPool。Key 不能为空，也不能带空白或控制字符。渠道清单和各自的根地址见 [`src/lib.rs`](src/lib.rs)。

## 用量信息

这家不提供用量接口。插件查不到用量时会如实说 `unsupported`。

## 限制与原因

- 只有 Coding Plan 和 Agent Plan 支持 Anthropic 协议。按量付费渠道只有 OpenAI 和 Responses 协议，也只有它支持向量嵌入。见 [`src/lib.rs`](src/lib.rs)。
- 视频下载走方舟官方 TOS 域名，下载时不发 API Key。哪些主机能用见 [`plugin.toml`](plugin.toml) 的 `http_allow_hosts`。
- Coding Plan 和 Agent Plan 在上游返回空目录时，会改用内置的种子目录。这份目录在 [`src/catalog.rs`](src/catalog.rs)。
- 网关路径对应的上游地址和支持的协议见 [`src/lib.rs`](src/lib.rs) 和 [`src/routing.rs`](src/routing.rs)。
