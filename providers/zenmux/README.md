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

## 供应商 Slug、手动模型与测试

模型目录同时读取 ZenMux 的 `/api/v1/models` 与 `/api/frontend/model/available/list`。前端详情按 `endpoints[].provider_slug` 给出同一模型的多个供应商时，插件会为每个供应商自动生成 `:provider_slug` 模型变体（名称带供应商名，并附带 `provider_slug` 与 `provider_name` 字段）；原始模型 ID 不带后缀，按 ZenMux 默认策略优先走原厂。模型列表按显示名称排序，每个基础模型后紧跟其供应商变体（按供应商名称排序）。插件会持久化最近一次成功的详情响应，详情接口偶发失败时沿用上次结果，模型变体与搜索能力不会消失。

设置页的「手动添加的模型（`custom_models`）」可填写 `vendor/model` 或 `vendor/model:provider_slug`，每行或逗号分隔；不在目录里的模型也会以最小元数据出现在模型列表，未写 Slug 时默认走原厂。

「测试模型与供应商（`test_model`）」动作只查询 ZenMux 目录与供应商列表，不消耗推理额度：检查模型 ID 是否存在，并在填写 Slug 时校验该 Slug 是否在 ZenMux 返回的供应商列表中。

## 用量信息

用管理 Key 能查 Builder 的 5 小时、7 天和本月额度窗口，也能查按量付费的美元余额。规则在 [`src/quota.rs`](src/quota.rs)。

## 限制与原因

- 对话和透传请求只做同协议转发，不换协议格式。生图端点对 Gemini 多模态生图模型做的转换见 [`src/media.rs`](src/media.rs)。
- Builder Plan 的上游限速只有 10–15 RPM。超限时返回 `429`，这把 Key 会冷却 5 秒。需要更平稳时，在池里多放几把 Key。
- 选模型推荐用的接口时，按 [`src/catalog.rs`](src/catalog.rs) 里的 `family_preferred_api` 规则选。网关路径对应的上游地址、支持的协议和端点清单都在 [`src/lib.rs`](src/lib.rs) 和 [`src/routing.rs`](src/routing.rs)。
