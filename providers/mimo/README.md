# `provider-mimo`（小米 MiMo）

接入小米 MiMo 模型供应商，隔离托管 Token Plan（CN / SGP / AMS）与按量付费（PAYG）四套渠道：

| Provider ID | 类型 | 上游域名 | 密钥前缀 | 缺省 KeyPool |
| --- | --- | --- | --- | --- |
| `mimo-plan-cn` | Token Plan 中国区 | `token-plan-cn.xiaomimimo.com` | `tp-` / `ttp-` | `provider-mimo/mimo-plan-cn` |
| `mimo-plan-sgp` | Token Plan 新加坡区 | `token-plan-sgp.xiaomimimo.com` | `tp-` / `ttp-` | `provider-mimo/mimo-plan-sgp` |
| `mimo-plan-ams` | Token Plan 阿姆斯特丹区 | `token-plan-ams.xiaomimimo.com` | `tp-` / `ttp-` | `provider-mimo/mimo-plan-ams` |
| `mimo` | 按量付费（PAYG） | `api.xiaomimimo.com` | `sk-` | `provider-mimo/mimo` |

## 能力说明

- **多协议推理与安全裁剪**：支持 `/v1/chat/completions`、`/v1/responses`、`/v1/messages`、`/v1/messages/count_tokens` 以及 PAYG `/v1/embeddings`，原样透传原生 `User-Agent`；出站生成请求按「谁小为准」将 `max_completion_tokens` / `max_tokens` / `max_output_tokens` 及 Anthropic `thinking.budget_tokens` 裁剪至模型真实上限（`<= 131,072`），并把 Chat 路径的 `reasoning_effort` 映射为 MiMo 原生 `thinking.type`（`"disabled"` / `"enabled"`）；
- **前缀防串账校验**：向 Token Plan 池放入 `sk-` 或向 PAYG 池放入 `tp-`/`ttp-` 时，在发出网络请求前直接拒绝并给出中文提示；
- **模型目录与种子回退**：拉取 `/v1/models` 并补全 `mimo-v2.6-pro`、`mimo-v2.6-flash`、`mimo-v2.6-pro-ultraspeed` 元数据（1M 上下文 / 128K（`131,072`）输出 / 视觉输入 / 二值思考开关 `["none", "high"]` / 显式 `web_search` 能力声明），Token Plan `/v1/models` 返回空或 404 时回退种子目录；
- **配额与每日用量**：Token Plan 查询 `/v1/platform/token_plan` 归一化为 `Credits` 窗口；PAYG 查询 `/v1/platform/balance`；面板支持 `test_connection` 与 `query_daily_usage`（按日用量与账单汇总）。

## 权限声明

- `http_allow_hosts`：`api.xiaomimimo.com`、`token-plan-cn.xiaomimimo.com`、`token-plan-sgp.xiaomimimo.com`、`token-plan-ams.xiaomimimo.com`
- `storage`：`false`
- `use_slots`：`[]`
