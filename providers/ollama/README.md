# Ollama (`provider-ollama`)

这是 ZenPie 的模型供应商插件（`slot = "provider"`，`activation = "lazy"`，见 [`plugin.toml`](plugin.toml)）。它连接你在局域网自建的 Ollama 服务或官方 Ollama Cloud（`ollama.com`），并自动发现已拉取的模型。

## 怎么接入

自建 Ollama 服务无需 API Key。在插件设置中填写服务地址（`base_url`），例如本机地址 `http://127.0.0.1:11434`、局域网地址 `http://192.168.1.50:11434` 或云端 `https://ollama.com`。访问本机或局域网地址前，请先在设置的「允许访问的主机地址（`granted_hosts`）」中添加对应主机名或 IP（如 `127.0.0.1`、`localhost` 或局域网 IP）。

仅当目标服务需要鉴权（如 Ollama Cloud 或带鉴权的反向代理）时，才需要在 KeyPool 中填入 API Key，插件会自动以 Bearer 令牌发送。

## 用量信息

本插件不提供用量或余额查询。Ollama 服务端仅返回已拉取模型列表，没有账户余额或时间窗口概念。

## 限制与原因

- 出于安全策略，宿主始终拦截云元数据（`169.254.0.0/16`）、链路本地（`fe80::/10`）、多播与 `0.0.0.0` / `::` 等危险地址。
- 支持 OpenAI Chat Completions、OpenAI Responses 与 Embeddings 透传，网关路径与上游地址映射定义在 [`src/lib.rs`](src/lib.rs)。
