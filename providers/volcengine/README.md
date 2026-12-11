# `provider-volcengine`（Volcengine Ark）

接入火山引擎方舟 Volcengine Ark 三套渠道：

| Provider ID | 类型 | OpenAI / Responses 根地址 | Anthropic 根地址 |
| --- | --- | --- | --- |
| `volcengine-coding` | Coding Plan | `https://ark.cn-beijing.volces.com/api/coding/v3` | `https://ark.cn-beijing.volces.com/api/coding` |
| `volcengine-agent` | Agent Plan | `https://ark.cn-beijing.volces.com/api/plan/v3` | `https://ark.cn-beijing.volces.com/api/plan` |
| `volcengine` | 按量付费（PAYG） | `https://ark.cn-beijing.volces.com/api/v3` | — |

## 能力说明

- **多协议直通**：支持 `/v1/chat/completions`、`/v1/responses`、Coding/Agent Plan `/v1/messages` 与 `/v1/messages/count_tokens`，以及 PAYG `/v1/embeddings`；
- **规范媒体路由（Seedream 生图 & Seedance 视频）**：支持 `POST /v1/images/generations`、`POST /v1/images/edits`（映射至 Ark `/images/generations`）、`POST /v1/videos`（映射至 `/contents/generations/tasks`）、`GET /v1/videos/{id}` 与 `GET /v1/videos/{id}/content`（零拷贝 `BodyHandle` 流式下载）；
- **原生联网搜索**：所有对话模型声明 `web_search: {"protocols": ["openai_responses"], "with_function_tools": true, "quirks": ["ark_minimal_tool"]}`；
- **Plan 种子目录**：Coding / Agent Plan 在 `/models` 返回空或 404 时回退到内置 `arkPlanModels`、`arkPlanImages`（Seedream）与 `arkPlanVideos`（Seedance）。

## 权限声明

- `http_allow_hosts`：`ark.cn-beijing.volces.com`、`ark-content-generation-cn-beijing.tos-cn-beijing.volces.com`、`ark-content-generation-v2-cn-beijing.tos-cn-beijing.volces.com`（新增后两项用于 `GET /v1/videos/{id}/content` 从方舟官方 TOS 零拷贝流式拉取生成视频，绝不向 TOS 域名转发 API Key）
- `storage`：`false`
- `use_slots`：`[]`
