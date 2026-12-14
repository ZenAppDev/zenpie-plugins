# ZenMux (`provider-zenmux`)

这是 ZenPie 的模型供应商插件（`slot = "provider"`，`activation = "lazy"`，见 [`plugin.toml`](plugin.toml)）。它接 ZenMux 服务，同时导出 Builder Plan 订阅和按量付费两种计费方式，并支持 `zenmux.ai` 与 `zenmux.dev` 双域名接入与自动切换。

## 怎么拿 Key

Builder Plan 的推理 Key 以 `sk-subs-` 或 `sk-ss-v1-` 开头。按量付费的推理 Key 以 `sk-payg-` 或 `sk-ai-v1-` 开头。前缀后面的内容不能为空，只能用字母、数字、下划线和连字符。把 Key 放错池，或者它不符合这个格式，插件会在发请求前拒绝它，并把它标记为失效。插件不会替你换计费方式。

Builder Plan 控制台：<https://zenmux.ai/platform/subscription>。按量付费控制台：<https://zenmux.ai/platform/pay-as-you-go>。

查用量要另外一把管理 Key。它以 `sk-mg-v1-` 或 `sk-mgmt-` 开头，在管理 Key 控制台创建：<https://zenmux.ai/platform/management>。把管理 Key 放进 `zenmux-management` 池。这个池名定义在 [`src/lib.rs`](src/lib.rs) 的 `MANAGEMENT_POOL`。不配管理 Key 不影响推理，只看不到额度。

## 双域名与自动切换

在部分网络环境中 `zenmux.ai` 可能无法直连。你可以在插件设置的「接口域名（`endpoint_domain`）」中选择：

- **`auto`（默认）**：优先访问 `zenmux.ai`；当遇到连接失败或超时错误时自动切换并缓存至 `zenmux.dev`（`mem.zenmux.active_domain` 易失缓存），减少后续请求等待；
- **`zenmux.ai`**：固定使用主域名；
- **`zenmux.dev`**：固定使用备用域名。

## 用量信息

用管理 Key 能查 Builder 的 5 小时、7 天和本月额度窗口，也能查按量付费的美元余额。规则在 [`src/quota.rs`](src/quota.rs)。

## 限制与原因

- 对话和透传请求只做同协议转发，不换协议格式。生图端点对 Gemini 多模态生图模型做的转换见 [`src/media.rs`](src/media.rs)。
- Builder Plan 的上游限速只有 10–15 RPM。超限时返回 `429`，这把 Key 会冷却 5 秒。需要更平稳时，在池里多放几把 Key。
- 选模型推荐用的接口时，按 [`src/catalog.rs`](src/catalog.rs) 里的 `family_preferred_api` 规则选。网关路径对应的上游地址、支持的协议和端点清单都在 [`src/lib.rs`](src/lib.rs) 和 [`src/routing.rs`](src/routing.rs)。
