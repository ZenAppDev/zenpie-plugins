# 用量记录与上下文分析（`observer-usage`）

在本地记录 AI 推理与 MCP 工具调用的历史追踪、多维用途归因、Token 与账单/参考费用汇总、缓存命中率与时间序列，以及按 8 大分区（系统提示词、工具定义、技能、记忆/指令、读取文件、工具返回、对话历史、上游追加）拆解的上下文窗口占比，并与主界面实时流转图、请求详情窗口及系统托盘联动。

## 核心特点

- **隐私优先，原文绝不落盘**：持久化存储（`usage-v2.json`）仅保留用途标签、路由、工具名、文件路径、分类标签与 Token 计数，不保存任何提示词或消息正文；可选的已脱敏预览内容仅存放在宿主易失内存（`mem.preview.*`），关闭预览开关或退出进程后自动清空。
- **全保留期按小时多维汇总**：`usage-v2.json` 按 Epoch 小时分桶并维护有界复合归因单元（`purpose` / `purpose_tag` / `billing_mode` / `agent` / `provider` / `model` / `route` / `key_id`）、按工具分桶与 8 分区上下文汇总，查询跨全保留期（最长 90 天）不受最近请求环形上限截断，并按请求 `tz_offset_mins` 生成小时或按日时间序列。近 7、30、90 天均含今天，24 小时仍使用滚动窗口。今日累计使用小时账本，瞬时速率和最新模型使用最近请求。
- **存储与迁移**：请求明细与小时账本使用同一次 CAS 写入。首次成功写入后才移除旧的 `traces-v2.json`。省略可还原的零值字段后若仍超过宿主单键 2 MiB 限制，先淘汰最旧的请求明细，再按时间淘汰最早的小时桶，累计总数保留。保留天数与明细条数均为上限。
- **统一网关费用与用途口径**：直接消费网关事件中的 `cost`（`billed_usd` / `list_usd` / `cache_saved_usd` / `has_pricing`）、`usage`（含 `cache_write_1h_tokens`）与 `attribution`（`purpose` / `billing_mode` / `session_id` / `route_name` / `key_label` / `subagent` / `parent_agent`）。
- **费用解析瀑布与未计价标记**：当网关未给出有效费率（`cost.has_pricing = false` 或缺失）时不直接记 $0，而是依次回退到非零 `cost_usd`、插件设置 `model_prices` 自定义模型单价 JSON 对象（如 `{"my-relay/gpt-5.4":{"input":1,"output":2}}`，键支持 `供应商/模型`、`供应商/前缀*`、`*/模型`、裸模型名/模型前缀通配、`供应商/*`，值支持对象或 `[输入, 输出]` 简写；优先级为精确 `供应商/模型` > `供应商/前缀*` > 任意供应商精确模型 > 任意供应商模型前缀通配 > `供应商/*`）、事件自带 `pricing` 费率（按输入总 Token 选 `over_200k` / `over_272k` / `tiers` 档位，1 小时缓存写未给单价时仅 Claude 按 2×输入价、其余按 5 分钟缓存写价）以及 `default_input_per_1m` / `default_output_per_1m` 兜底单价。按量计费（`payg`）且找不到任何单价的请求标记 `has_pricing: false`，并按小时与维度桶累计 `unpriced_requests`；订阅、免费、本地及无 Token 的工具调用不记为未计价。订阅与免费模式实付记 $0，刊例折算记入 `list_usd`。
- **供应商实测校准与纯净 MCP 记录**：上游返回真实输入 Token 后自动按比例校准 8 分区占比；自动忽略 MCP 协议握手、目录发现与 `zenpie_find_tools` 控制消息，对同一次 `tools/call` 的 `mcp.tool_called` 与 `request.completed` 去重归并。

## 清单与权限（`plugin.toml`）

- 插件 ID：`observer-usage`（版本 `0.2.5`，要求宿主 `>= 0.0.6`）
- 槽位：`observer`（多例模块 `default`）
- 最小权限：仅 `storage = true`（零外网请求权限、零本机文件读取权限）
- 超时限制：`call_timeout_ms = 10000`

## 动作契约（`ui-decl#invoke-action`）

- `usage-recorder-info`：返回能力声明（`capability = "usage-recorder"`、`schema_version = 2`）与当前保留/预览配置。
- `usage-summary`：按时间范围（`today` / `24h` / `7d` / `30d` / `90d` / `all`）、时区偏移与全维度筛选条件（`purpose` / `purpose_tag` / `billing_mode` / `agent` / `provider` / `model` / `route` / `key_id` / `session_id`）返回总请求、Token 细分、缓存命中率、延迟（含 `p95_latency_ms`）、吞吐速率、账单/参考费用、时间序列 `timeseries` 以及 9 个维度分桶（`by_purpose`、`by_billing_mode`、`by_agent`、`by_provider`、`by_model`、`by_route`、`by_key`、`by_tool`、`by_context_part`）。
- `usage-list-traces`：按 `request_id`、`kind`、`purpose`、`purpose_tag`、`billing_mode`、`agent`、`provider`、`model`、`route`、`key_id`、`session_id`、`status_class` 与全文 `search` 分页查询请求记录。
- `usage-get-trace-detail`：返回单条请求的完整归因、路由跳点、工具调用与校准后的 8 分区上下文明细。
- `usage-get-prompt-text`：按分区与条目按需读取内存中的已脱敏内容预览。
- `usage-flow-metrics`：为实时流转图与托盘提供最近速率、首字延迟及各节点今日累计指标。
- `usage-clear`：按范围（`all` / `traces` / `previews`）清空本地用量记录或内存预览。
