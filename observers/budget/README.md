# 费用统计与预算提醒（`observer-budget`）

在本地按模型、AI 工具与时间窗口统计请求次数、Token 细分用量（输入、输出、缓存读取、缓存写入、1h 缓存写入、思考 Token）和花费，并在接近或超出每日/每月预算时触发去重告警（可选 HTTP / HTTPS Webhook 推送，支持内网与本机地址），同时向用量概览提供 `budget-status` 查询契约。

## 核心特点

- **单一网关费用源**：直接消费网关事件中的规范 `cost.billed_usd`（开启 `include_subscription_list_cost` 时订阅类调用消费 `cost.list_usd`）与规范 5 项 Token 口径（无缓存/思考重复计费）；缺省时回退 `pricing`（支持 `over_200k` / `over_272k` 与 `cache_write_1h`）或自定义 `model_rates`。
- **MCP 噪声过滤与去重**：自动忽略 MCP 握手与目录发现控制消息，并对同一 `request_id` 的 `mcp.tool_called` 与 `request.completed` 去重。
- **按小时分桶时区查询**：内部维护有界按小时分桶账本（`ledger-v1.json`，schema v2），`budget-status` 按请求 `now_ms` 与 `tz_offset_mins` 计算本地当日与本月花费及各维度预算规则状态。
- **并发安全落盘**：账本通过乐观 CAS 读写更新，Webhook HTTP 推送在 CAS 外执行。

## 清单与权限（`plugin.toml`）

- 插件 ID：`observer-budget`（版本 `0.1.0`，要求宿主 `>= 0.0.6`）
- 槽位：`observer`（多例模块 `default`）
- 最小权限：`storage = true`（Webhook 域名由用户在设置页通过 `granted_hosts` 动态放行，密钥存于 `observer-budget-webhook` 密钥池）
- 超时限制：`call_timeout_ms = 10000`

## 界面与查询动作

- `budget-status`：按 `now_ms` 与 `tz_offset_mins` 返回当日/本月花费、预算上限、告警级别与分维度预算规则状态（`capability = "budget-tracker"`）。
- `test_alert`：向已配置的 HTTP / HTTPS Webhook 发送一条测试告警。
- `export_ledger`：导出当前本地累计账单 JSON。
- `reset_ledger`：清空本地费用与用量记录。
