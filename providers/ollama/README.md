# Ollama (`provider-ollama`)

这是 ZenPie 的模型供应商插件（`slot = "provider"`，`activation = "lazy"`，见 [`plugin.toml`](plugin.toml)）。它连接你在局域网自建的 Ollama 服务或官方 Ollama Cloud（`ollama.com`），并自动发现已拉取的模型。

## 怎么接入

自建 Ollama 服务无需 API Key。在插件设置中填写服务地址（`base_url`），例如局域网地址 `http://192.168.1.50:11434` 或云端 `https://ollama.com`。访问局域网地址前，请先在设置的「额外放行主机（`allow_hosts`）」中添加对应主机名或 IP。

仅当目标服务需要鉴权（如 Ollama Cloud 或带鉴权的反向代理）时，才需要在 KeyPool 中填入 API Key，插件会自动以 Bearer 令牌发送。

## 用量信息

本插件不提供用量或余额查询。Ollama 服务端仅返回已拉取模型列表，没有账户余额或时间窗口概念。

## 限制与原因

- 出于安全策略，回环地址（如 `127.0.0.1`、`localhost`、`::1`）会被拒绝；若 Ollama 运行在同机，请以 `OLLAMA_HOST=0.0.0.0:11434` 启动监听局域网网卡，再使用局域网 IP 访问。
- 支持 OpenAI Chat Completions、OpenAI Responses 与 Embeddings 透传，网关路径与上游地址映射定义在 [`src/lib.rs`](src/lib.rs)。
