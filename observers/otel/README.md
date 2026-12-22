# OpenTelemetry 监控导出（`observer-otel`）

将 ZenPie 网关的对话调用链路、耗时、Token 细分指标与费用批量组装为标准 OTLP/HTTP JSON，通过 `http://` 或 `https://`（支持自建内网与本机 `http://otel-collector:4318`）上报到 Grafana、Jaeger、Tempo 或 Langfuse 等监控平台。

## 核心特点

- **完整 GenAI 指标与属性**：支持导出输入/输出 Token、缓存读取/写入（含 1h 写入）Token、思考 Token（`gen_ai.usage.*`）、归因属性（`zenpie.purpose`、`zenpie.billing_mode`、`zenpie.route`、`zenpie.session_id`）以及账单/参考费用（`gen_ai.usage.cost_usd`、`zenpie.cost.billed_usd`、`zenpie.cost.list_usd`）。
- **易失内存队列 + CAS 并发安全**：待上报事件缓存在宿主内存键 `mem.otel.queue` / `mem.otel.stats`，通过乐观 CAS 原子入队和取出批次，HTTP 上报在 CAS 外执行，避免热路径写盘与并发丢数据。
- **调用超时安全**：单次 HTTP 上报超时上限钳制在 6000 ms，确保同时发送 `/v1/traces` 和 `/v1/metrics` 仍在 15 秒插件调用时限内。

## 清单与权限（`plugin.toml`）

- 插件 ID：`observer-otel`（版本 `0.0.6`，要求宿主 `>= 0.0.6`）
- 槽位：`observer`（多例模块 `default`）
- 最小权限：`storage = true`（接收端域名由用户在设置页通过 `granted_hosts` 动态放行，令牌存于 `observer-otel-auth` 密钥池）
- 超时限制：`call_timeout_ms = 15000`

## 界面动作

- `flush_now`：立即上报当前缓存在队列中的全部事件。
- `test_export`：发送一条健康检查链路记录，验证接收端连通性。
- `clear_queue`：清空尚未上报的本地队列。
