# provider-kiro

ZenPie 官方模型供应商插件，接入 **AWS Kiro**（支持 Claude / Kiro 系列模型），并在 Wasm 沙箱内通过纯 Rust 实现 **AWS EventStream 二进制帧 ↔ Anthropic `/v1/messages`（SSE 与非流式 JSON）** 双向协议转译。

## 支持的认证方式

1. **AWS Builder ID / IAM Identity Center 设备码（`device_code`）**
   - 自动向 `oidc.{region}.amazonaws.com` 完成 OIDC 客户端动态注册（`/client/register`）与设备授权（`/device_authorization`），轮询 `/token` 并支持 `refresh_token` 自动刷新；
   - 默认支持 AWS Builder ID（`https://view.awsapps.com/start`），也可在高级设置里自定义企业 IAM Identity Center `start_url` 与区域（`us-east-1` / `eu-central-1`）。
2. **Kiro Desktop 社交 OAuth 凭据导入**
   - 可直接在密钥框粘贴本机 `~/.aws/sso/cache/kiro-auth-token.json` 的 JSON 内容；
   - 遇到 `401` 时自动通过 `prod.{region}.auth.desktop.kiro.dev/refreshToken` 刷新短期令牌。
3. **Kiro API Key（`ksk_...`）**
   - 支持直接填入 `ksk_` 开头的 Kiro API Key，使用 `tokentype: API_KEY` 请求头访问 `management.{region}.kiro.dev` 与 `runtime.{region}.kiro.dev`。

## 核心能力

- **推理协议**：对外声明标准 `anthropic`（`POST /v1/messages`），流式请求经宿主管线零缓冲实时转译为 Anthropic SSE（支持正文、思考内容 `thinking_delta` / `signature_delta` / `redacted_thinking` 及增量 `tool_use`），非流式请求自动聚合为完整 Anthropic Message JSON；借助 `protocol-bridge` 自动支持 OpenAI Chat / Responses / Gemini 入口。
- **前缀缓存保护**：自动剥离 Claude Code 注入的 `x-anthropic-billing-header` 行，确保 Kiro 端提示词缓存稳定命中。
- **动态模型目录与配额**：调用 `ListAvailableModels` / `List-Available-Models` 动态发现账号可用模型（离线回退内置 Claude / Kiro 种子目录），并经 `getUsageLimits` 展示主积分与免费试用额度。
