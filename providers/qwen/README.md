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
- **Token Plan 种子回退**：当 Token Plan `/compatible-mode/v1/models` 返回空或 404 时，自动回退到内置 `alibabaPlanModels` 种子目录。

## 权限声明

- `http_allow_hosts`：`dashscope.aliyuncs.com`、`dashscope-intl.aliyuncs.com`、`token-plan.cn-beijing.maas.aliyuncs.com`、`token-plan.maas.qianwenaiapi.com`、`token-plan.ap-southeast-1.maas.aliyuncs.com`
- `storage`：`false`
- `use_slots`：`[]`
