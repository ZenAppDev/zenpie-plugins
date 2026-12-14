# 费用统计与预算提醒（`observer-budget`）

在本地按模型与 AI 工具统计请求次数、Token 细分用量（输入、输出、缓存读取、缓存写入、思考 Token）和费用，并在接近或超出每日/每月预算时触发去重告警（可选 HTTP / HTTPS Webhook 推送，支持内网与本机地址）。

## 核心特点

- **精确费用优先**：优先采用网关事件中自带的 `cost_usd` 或按百万 Token 细分的 `pricing`（覆盖输入、输出、缓存读/写与思考 Token）；缺省时按自定义模型前缀单价（`model_rates`）或默认单价估算。
- **并发安全落盘**：账本（`ledger-v1.json`）通过乐观 CAS 读写更新，Webhook HTTP 推送在 CAS 外执行，避免并发事件互相覆盖。
- **高基数保护与自动滚动**：按模型和按 Agent 最多保留 128 个分桶（超出归入 `(other)`），按天记录最多保留 90 天。

## 清单与权限（`plugin.toml`）

- 插件 ID：`observer-budget`（版本 `0.0.3`，要求宿主 `>= 0.0.6`）
- 槽位：`observer`（多例模块 `default`）
- 最小权限：`storage = true`（Webhook 域名由用户在设置页通过 `granted_hosts` 动态放行，密钥存于 `observer-budget-webhook` 密钥池）
- 超时限制：`call_timeout_ms = 10000`

## 界面动作

- `test_alert`：向已配置的 HTTP / HTTPS Webhook 发送一条测试告警。
- `export_ledger`：导出当前本地累计账单 JSON。
- `reset_ledger`：清空本地费用与用量记录。
