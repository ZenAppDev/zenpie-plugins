# Mistral AI (`provider-mistral`)

Mistral AI 官方模型供应商插件（`slot = "provider"`，`cardinality = "multi"`，`activation = "lazy"`），在 `zenpie` 中运行（插件 ABI 1.0）。

## Capabilities

- `list-providers`：导出 `mistral`，支持协议 `openai`、`openai_responses`，鉴权 `api_key`，声明 `quota_supported: false`。
- `call`：零拷贝句柄直通（仅支持 `POST`），支持：
  - `/v1/chat/completions` → `https://api.mistral.ai/v1/chat/completions`
  - `/v1/responses` → `https://api.mistral.ai/v1/responses`
  - `/v1/embeddings` → `https://api.mistral.ai/v1/embeddings`
- `models`：实时调用 `GET https://api.mistral.ai/v1/models`，自动识别对话模型与 Embeddings 模型（如 `mistral-embed`），解析视觉、推理与上下文上限元数据，支持可选模型白名单。
- `quota`：返回 `unsupported`（Mistral AI 不提供 API 余额查询接口）。
- `ui-decl`：`form_settings` 声明式设置页，提供密钥配置、模型白名单与 `test_connection` 连接测试。

## Capabilities & Safety

| 清单字段 | 值 | 原因 |
| --- | --- | --- |
| `http_allow_hosts` | `["api.mistral.ai"]` | Mistral AI 官方 API 域名 |
| `allow_private_network` | `false` | 仅访问公网 HTTPS 官方接口 |
| `use_slots` | `[]` | 不跨槽位调用其它插件 |
| `storage` | `false` | 不持久化状态；API Key 全部由宿主 KeyPool 加密保存 |
| `agent_paths` / `probe_binaries` | `[]` | 不访问本地文件或外部进程 |
| `limits.call_timeout_ms` | `600000` | 对齐长流式推理超时预算 |

## 构建与测试

```bash
cargo fmt -p provider-mistral -- --check
cargo clippy -p provider-mistral --all-targets -- -D warnings
cargo test -p provider-mistral
```
