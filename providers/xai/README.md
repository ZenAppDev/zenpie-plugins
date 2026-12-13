# xAI Grok (`provider-xai`)

这是 ZenPie 的模型供应商插件（`slot = "provider"`，`activation = "lazy"`，见 [`plugin.toml`](plugin.toml)）。它接 xAI 一家服务，调用 Grok 模型。

## 怎么拿 Key

在 <https://console.x.ai> 创建 `xai-...` 开头的 API Key，放进 KeyPool。

## 用量信息

这家不提供用量接口。xAI 只能在控制台看用量和余额，API 查不到。插件会如实返回 `unsupported`。

## 限制与原因

- 视频下载走官方 CDN 域名 `vidgen.x.ai`，下载时不带 API Key。这个域名声明在 [`plugin.toml`](plugin.toml) 的 `http_allow_hosts`。
- 网关路径对应的上游地址见 [`src/lib.rs`](src/lib.rs) 的 `upstream_url` 和 [`src/media.rs`](src/media.rs)。
