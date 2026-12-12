# `provider-codex`（ChatGPT Codex）

通过 ChatGPT 官方 OAuth 登录接入你的 **ChatGPT Plus / Pro / Team / Enterprise** 订阅模型（`https://chatgpt.com/backend-api/codex`），无需单独购买按量 API Key。

## 登录方式

支持两种 OAuth 授权方式（凭据由宿主以 `enc:v1:` 加密保存于 KeyPool `provider-codex/codex`）：

1. **设备码登录（`device_code`，推荐默认）**：
   - 自动向 `https://auth.openai.com/api/accounts/deviceauth/usercode` 申请一次性设备码；
   - 在浏览器打开 `https://auth.openai.com/codex/device` 输入设备码完成登录，ZenPie 自动轮询换取 `access_token` 与 `refresh_token` 并解析 `ChatGPT-Account-ID`。
2. **浏览器账号登录（`oauth`，PKCE 回填）**：
   - 当所在工作区未开启设备码授权时使用；
   - 浏览器跳转至 `http://localhost:1455/auth/callback?code=...&state=...`（页面无法打开属正常现象），复制地址栏完整链接粘贴到「回填授权码」即可完成登录。

## 能力说明

- **协议支持**：原生对接 OpenAI Responses 协议（`openai_responses`，`/v1/responses` 与 `/v1/responses/compact`）；配合 ZenPie `protocol-bridge` 自动支持 OpenAI Chat、Anthropic Claude 与 Google Gemini 客户端互转调用。
- **Codex 后端兼容规整**：自动强制 `store: false`、`stream: true`、补全顶层 `instructions` 并清理后端不支持的参数；若客户端请求非流式响应（`stream: false`），插件自动聚合 SSE 终态事件返回标准 JSON。
- **自动刷新令牌**：遇到上游 `401` 时自动使用 `refresh_token` 换取新令牌并缓存到插件隔离存储后重试一次。
- **动态模型目录**：调用 `/backend-api/codex/models` 同步账号可用模型、上下文长度与推理档位，并附带原生 `web_search` 能力声明。
- **多窗口配额查询**：调用 `/backend-api/wham/usage` 解析 5 小时主窗口、7 天次窗口、代码评审窗口与额外 Credits 状态。

## 权限声明

- `http_allow_hosts`：`auth.openai.com`、`chatgpt.com`
- `storage`：`true`（保存进行中的 OAuth 授权会话与刷新后的短期令牌缓存）
- `use_slots`：`[]`
