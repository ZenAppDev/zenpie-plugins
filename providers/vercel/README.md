# Vercel AI Gateway (`provider-vercel`)

这是 ZenPie 的模型供应商插件（`slot = "provider"`，`activation = "lazy"`，见 [`plugin.toml`](plugin.toml)）。它接 Vercel AI Gateway 一家服务，主机是 `ai-gateway.vercel.sh`。

## 怎么拿 Key

在 <https://vercel.com/ai-gateway> 拿到 API Key，放进 KeyPool。Key 不能为空，也不能带空白或控制字符。

## 用量信息

能看到美元余额。如果账户有 Token Pass，还能看到它的剩余额度和重置时间。规则在 [`src/lib.rs`](src/lib.rs) 的 `parse_credits_quota`。

## 限制与原因

- 网关路径对应的上游地址见 [`src/lib.rs`](src/lib.rs) 的 `upstream_url`。
