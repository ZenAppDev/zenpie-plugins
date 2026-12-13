# SiliconFlow (`provider-siliconflow`)

SiliconFlow 硅基流动模型供应商插件（`slot = "provider"`，`cardinality = "multi"`，`activation = "lazy"`），在 `zenpie` 中运行（插件 ABI 1.0）。

同时导出 **国内站（CN）** 与 **国际站（Global）** 两个独立渠道，各自使用同名 KeyPool：

| provider id | 区域 | 上游地址 | 缺省 KeyPool | 控制台 |
| --- | --- | --- | --- | --- |
| `siliconflow-cn` | 国内站（CN） | `https://api.siliconflow.cn/v1` | `provider-siliconflow/siliconflow-cn` | `https://cloud.siliconflow.cn` |
| `siliconflow-global` | 国际站（Global） | `https://api.siliconflow.com/v1` | `provider-siliconflow/siliconflow-global` | `https://cloud.siliconflow.com` |

## Capabilities

- `list-providers`：导出 `siliconflow-cn` 与 `siliconflow-global`，协议 `openai`，鉴权 `api_key`，声明 `quota_supported: true`。
- `call`：零拷贝句柄直通（仅支持 `POST`），支持：
  - `/v1/chat/completions` → `https://{host}/v1/chat/completions`
  - `/v1/embeddings` → `https://{host}/v1/embeddings`
  - `/v1/rerank` → `https://{host}/v1/rerank`
- `models`：实时调用 `GET https://{host}/v1/models`，自动识别对话、Embeddings 与 Rerank 模型，支持可选模型白名单。
- `quota`：调用 `GET https://{host}/v1/user/info`：
  - 解析 `data.totalBalance` 为 `ProviderQuotaSnapshot`（国内站 `CNY` `¥`，国际站 `USD` `$`）；
  - 当上游返回接口已下线响应（`HTTP 410` 或业务码 `code == 20092`）时保持推理 Key 健康，返回 `unsupported` 并给出前往 `cloud.siliconflow.cn` / `cloud.siliconflow.com` 控制台查看余额的中文指引。
- `ui-decl`：`form_settings` 声明式设置页，提供国内/国际双站密钥输入框、模型白名单与 `test_connection` 连接测试。
