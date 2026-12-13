# MiniMax (`provider-minimax`)

这是 ZenPie 的模型供应商插件（`slot = "provider"`，`activation = "lazy"`，见 [plugin.toml](plugin.toml)）。它接的是 MiniMax 的国际站（`api.minimax.io`）和国内站（`api.minimaxi.com`）。两个站点的账号互不通用，Key 不能混用。

## 怎么拿 Key

在控制台创建 API Key：国际站在 <https://platform.minimax.io/user-center/basic-information/interface-key>，国内站在 <https://platform.minimaxi.com/user-center/basic-information/interface-key>。把 Key 加进对应站点的 KeyPool。同一个站点里，按量付费 Key 和编程套餐 Key（以 `sk-cp-` 开头）可以放进同一个池，MiniMax 服务端会按 Key 自动判断怎么计费。

模块设置 `default` 的 `region` 选 `both`（默认，两站都启用）、`cn` 或 `global`。国内站主机可以用 `cn_host` 在 `api.minimaxi.com` 和 `api.minimax.cn` 之间切换，别的域名会被拒绝，这是为了防止 Key 被发往非官方主机。

在 `router-core` 里这样指向本插件：

```json
{
  "routes": [
    {"name": "minimax-m4", "strategy": "failover", "candidates": [
      {"plugin": "provider-minimax", "provider": "minimax-cn", "model": "MiniMax-M4", "protocols": ["anthropic", "openai", "openai_responses"]},
      {"plugin": "provider-minimax", "provider": "minimax", "model": "MiniMax-M4", "protocols": ["anthropic", "openai", "openai_responses"]}
    ]}
  ],
  "aliases": {"MiniMax-M4": "minimax-m4"}
}
```

## 用量信息

编程套餐 Key（`sk-cp-`）能看到主额度当前窗口和 7 天窗口的用量、剩余额度和重置时间。按量付费 Key 没有编程套餐窗口，查用量时会返回不支持，这个结果不会影响 Key 继续用于推理。

## 限制与原因

- 密钥被判定不可用，原因是这些上游应答，定义在 [src/routing.rs](src/routing.rs) 的 `key_outcome`：
  - `1002`、`2045`、`1039`：限流，只记录，不摘 Key；
  - `1008`、`2056`：余额或套餐耗尽，冷却后换下一把 Key；
  - `401`，或 `403` 带 `1004`、`2049` 这类鉴权错误：Key 无效或放错了站点，立即摘除；
  - `403` 带 `1026`、`1027`：内容安全拦截，和 Key 本身无关，不摘 Key。
- 网关路径和上游地址的对应关系定义在 [src/routing.rs](src/routing.rs)，用量窗口的解析在 [src/quota.rs](src/quota.rs)。
