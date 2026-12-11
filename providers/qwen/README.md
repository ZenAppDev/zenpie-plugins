# `provider-qwen`（Alibaba Qwen）

接入阿里云百炼 DashScope 与 Qwen / Alibaba Token Plan 五套渠道：

| Provider ID | 区域 | 上游主机 | 额外透传接口 |
| --- | --- | --- | --- |
| `qwen-cn` | 国内 | `dashscope.aliyuncs.com` | `/v1/embeddings`、`/v1/rerank` |
| `qwen-global` | 国际 | `dashscope-intl.aliyuncs.com` | `/v1/embeddings` |
| `bailian-token-plan` | 国内 | `token-plan.cn-beijing.maas.aliyuncs.com` | `/v1/systemone` |
| `qwen-token-plan` | 国内 | `token-plan.maas.qianwenaiapi.com` | — |
| `alibaba-token-plan` | 国际 | `token-plan.ap-southeast-1.maas.aliyuncs.com` | — |

## 能力说明

- **协议直通**：五套渠道均支持 `/v1/chat/completions`（OpenAI）与 `/v1/messages` / `/v1/messages/count_tokens`（Anthropic）；
- **规范媒体路由（Wanx 生图 & Wan 视频）**：支持 `POST /v1/images/generations`、`POST /v1/images/edits`（`qwen-image` 走 `multimodal-generation/generation`，`wanx*` 走 `text2image`/`image2image` + 任务轮询）、`POST /v1/videos`（`video-synthesis` + `X-DashScope-Async: enable`）、`GET /v1/videos/{id}`（`/api/v1/tasks/{id}`）与 `GET /v1/videos/{id}/content`（零拷贝 `BodyHandle` 流式下载）；
- **模型目录与元数据**：内置并识别 Wanx 生图（`wanx2.1-t2i-turbo`、`wanx2.1-t2i-plus`、`qwen-image`）与 Wan 视频（`wan2.1-t2v-turbo`、`wan2.1-t2v-plus`、`wan2.1-i2v-turbo`）模型，显式声明 `web_search` 空能力；
- **Token Plan 种子回退**：当 Token Plan `/compatible-mode/v1/models` 返回空或 404 时，自动回退到内置 `alibabaPlanModels` 种子目录。

## 权限声明

- `http_allow_hosts`：`dashscope.aliyuncs.com`、`dashscope-intl.aliyuncs.com`、`token-plan.cn-beijing.maas.aliyuncs.com`、`token-plan.maas.qianwenaiapi.com`、`token-plan.ap-southeast-1.maas.aliyuncs.com`，以及 DashScope 官方 OSS 结果下载主机 `dashscope-result-bj.oss-cn-beijing.aliyuncs.com`、`dashscope-result-sh.oss-cn-shanghai.aliyuncs.com`、`dashscope-result-wlcb.oss-cn-wulanchabu.aliyuncs.com`、`dashscope-result-sgp.oss-ap-southeast-1.aliyuncs.com`（新增四项仅用于 `GET /v1/videos/{id}/content` 流式下载生成视频，不发送 API Key）
- `storage`：`false`
- `use_slots`：`[]`
