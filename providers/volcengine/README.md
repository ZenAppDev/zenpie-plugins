# `provider-volcengine`（Volcengine Ark）

接入火山引擎方舟 Volcengine Ark 三套渠道：

| Provider ID | 类型 | OpenAI / Responses 根地址 | Anthropic 根地址 |
| --- | --- | --- | --- |
| `volcengine-coding` | Coding Plan | `https://ark.cn-beijing.volces.com/api/coding/v3` | `https://ark.cn-beijing.volces.com/api/coding` |
| `volcengine-agent` | Agent Plan | `https://ark.cn-beijing.volces.com/api/plan/v3` | `https://ark.cn-beijing.volces.com/api/plan` |
| `volcengine` | 按量付费（PAYG） | `https://ark.cn-beijing.volces.com/api/v3` | — |

## 能力说明

- **多协议直通**：支持 `/v1/chat/completions`、`/v1/responses`、Coding/Agent Plan `/v1/messages` 与 `/v1/messages/count_tokens`，以及 PAYG `/v1/embeddings`；
- **原生联网搜索**：所有对话模型声明 `web_search: {"protocols": ["openai_responses"], "with_function_tools": true, "quirks": ["ark_minimal_tool"]}`；
- **Plan 种子目录**：Coding / Agent Plan 在 `/models` 返回空或 404 时回退到内置 `arkPlanModels` 与 `arkPlanImages`。

## 权限声明

- `http_allow_hosts`：`ark.cn-beijing.volces.com`
- `storage`：`false`
- `use_slots`：`[]`
