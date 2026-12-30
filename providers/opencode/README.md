# `provider-opencode`（OpenCode Go / Zen）

ZenPie 的模型供应商插件（`slot = "provider"`，`activation = "lazy"`，见 [plugin.toml](plugin.toml)）。一个插件导出两个渠道，渠道清单与地址定义在 [src/lib.rs](src/lib.rs)：

| provider id | 计费方式 | 推理根地址 | 额度查询 |
| --- | --- | --- | --- |
| `opencode-go` | Go 订阅（`plan = "subscription"`） | `https://opencode.ai/zen/go` | 支持（`/v1/usage`） |
| `opencode` | 按量付费 PAYG（`plan = "payg"`） | `https://opencode.ai/zen` | 不支持（Console 网页 Billing 查看，余额耗尽返回 HTTP 402） |

## 登录与密钥

- **API Key**：在 <https://opencode.ai/console> 的 API keys 页面创建（`oc_sk_...`），分别填进对应渠道的密钥池 `opencode-go` / `opencode`。
- **设备码 OAuth**：调用 `POST https://opencode.ai/console/auth/device/code`（client_id `opencode-cli`）拿设备码，用户打开验证链接确认后轮询 `POST /auth/device/token` 换 `access_token` / `refresh_token` / `org_id`；令牌带 `expires_at`，过期或推理遇到 `401` 时用 `refresh_token` 刷新并重试一次。登录状态存在 KeyPool 里（`auth_type = "oauth"` JSON）。
- 设备码端点只需要 `opencode.ai` 一个主机；`plugin.toml` 的 `http_allow_hosts` 也只有它。

## 接口与请求头

网关路径到上游的映射实测确认：

| 网关路径 | 上游路径 |
| --- | --- |
| `/v1/chat/completions` | `{root}/v1/chat/completions` |
| `/v1/responses` | `{root}/v1/responses` |
| `/v1/messages` | `{root}/v1/messages` |
| `/v1/messages/count_tokens` | `{inference}/anthropic/v1/messages/count_tokens` |
| `/v1/embeddings` | `{inference}/openai/v1/embeddings` |
| `/v1/systemone` | `{inference}/systemone/v1/systemone` |
| `/v1beta/models/{model}:generateContent` | `{inference}/google/v1beta/models/{model}:generateContent` |

`{root}` 是渠道推理根地址，`{inference}` 是 `https://opencode.ai/inference` 或 `https://opencode.ai/inference/go`。

请求头遵循 OpenCode 官方对第三方客户端的要求与 pi（`badlogic/pi-mono`）的接法：

- `User-Agent`：客户端自带非通用库 UA（如 `codex_cli_rs/...`、`claude-cli/...`）时原样透传；缺失或为 `OpenAI/JS`、`python-httpx`、`curl` 等通用 UA 时用 `zenpie-opencode/<版本>`（设置 `user_agent` 可覆盖）。不伪造官方 `opencode/` UA 或 `x-opencode-client: cli`。
- `x-opencode-session`：优先透传客户端已有会话 ID（`x-opencode-session` / `x-session-affinity` / `x-session-id` / 请求体 `metadata.session_id`），否则按首条用户消息哈希生成稳定 ID，保证同一对话轮次路由一致；embeddings 与 systemone 请求不发该头。

## 模型目录

`GET {root}/v1/models` 实时拉取，解析 chat / embedding / decision 三类模型，输出 `protocols`、`preferred_protocol`、`limit`（同时写入 `max_tokens` / `max_output_tokens`）、`capabilities`、`reasoning_efforts` 与 `cost`（USD / 百万 token，遇阶梯价或倍率不输出）。官方将免费模型限定给官方客户端（第三方返回 403），默认不列入目录；设置 `include_free: true` 可把免费模型收进来。设置 `models` 或按渠道分节的白名单可过滤；实时拉取失败或为空时回退到内置种子目录（[src/catalog.rs](src/catalog.rs)）。

## 用量查询

`opencode-go` 查询 `GET https://opencode.ai/zen/go/v1/usage`，返回 `rolling`（5 小时）、`weekly`、`monthly` 三个窗口的 `percent` / `status` / `resetsAt`，映射为 ZenPie 标准配额视图。`opencode`（PAYG）没有公开的余额查询接口，返回 `unsupported`。
