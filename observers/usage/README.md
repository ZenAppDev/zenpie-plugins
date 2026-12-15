# 用量记录与上下文分析（`observer-usage`）

在本地记录 AI 推理与 MCP 工具调用的历史追踪、Token 与估算费用汇总、缓存命中率，以及按 8 大分区（系统提示词、工具定义、技能、记忆/指令、读取文件、工具返回、对话历史、上游追加）拆解的上下文窗口占比，并与主界面实时流转图、请求详情抽屉及系统托盘小窗口联动。

## 核心特点

- **隐私优先，原文绝不落盘**：持久化存储（`ledger-v1.json`、`traces-v1.json`）仅保留工具名、文件路径、分类标签与 Token 计数，不保存任何提示词或消息正文；可选的已脱敏预览内容仅存放在宿主易失内存（`mem.preview.*`），易失配额紧张时自动优先淘汰最旧预览键保障最新请求写入，关闭预览开关或退出进程后自动清空。
- **供应商实测校准**：上游返回真实输入 Token 后自动按比例校准各分区与单项占比；若上游实测超出估算 2 倍且差值达到 1,024 Token，则保持原估算并将差额归入「上游追加（`upstream`）」。
- **并发安全落盘**：账本与请求环形记录通过乐观 CAS 读写更新，避免高并发流式请求互相覆盖。
- **纯净 MCP 工具记录**：自动忽略 MCP 协议握手、目录发现与内部工具查找控制消息（`initialize`、`ping`、`tools/list`、`notifications/*`、`zenpie_find_tools` 等），对同一次 `tools/call` 的 `mcp.tool_called` 与 `request.completed` 事件去重归并并记录清洗后的真实工具名；在实时流转图指标中同步归入 `by_provider["mcp"]`（或真实上游模型供应商）与 `recent_edges`，同时不干扰推理 `tok/s`。
- **稳健输出速率计算**：计算汇总与实时流转图 `tok/s` 时，对非流式、整包缓冲或隐藏服务端思考导致的极短解码窗口自动回退端到端总耗时，避免输出速率虚高。

## 清单与权限（`plugin.toml`）

- 插件 ID：`observer-usage`（版本 `0.0.4`，要求宿主 `>= 0.0.6`）
- 槽位：`observer`（多例模块 `default`）
- 最小权限：仅 `storage = true`（零外网请求权限、零本机文件读取权限）
- 超时限制：`call_timeout_ms = 10000`

## 动作契约（`ui-decl#invoke-action`）

- `usage-recorder-info`：返回能力声明（`capability = "usage-recorder"`）与当前保留/预览配置。
- `usage-summary`：按时间范围（`today` / `24h` / `7d` / `30d`）返回总请求、Token 细分、缓存命中率、延迟与估算费用，以及按模型、供应商、AI 工具与工具名分桶明细。
- `usage-list-traces`：按类型、AI 工具、供应商、模型、状态或 `request_id` 分页查询请求记录。
- `usage-get-trace-detail`：返回单条请求的完整路由跳点、工具调用与校准后的 8 分区上下文明细。
- `usage-get-prompt-text`：按分区与条目按需读取内存中的已脱敏内容预览（关闭或淘汰时返回明确原因）。
- `usage-flow-metrics`：为实时流转图与托盘小窗口提供最近速率、首字延迟及各节点今日累计指标。
- `usage-clear`：按范围（`all` / `traces` / `previews`）清空本地用量记录或内存预览。
