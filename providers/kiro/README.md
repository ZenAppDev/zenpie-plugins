# provider-kiro

ZenPie 官方模型供应商插件，接入 **AWS Kiro**（支持 Claude / Kiro 系列模型），并在 Wasm 沙箱内通过纯 Rust 实现 **AWS EventStream 二进制帧 ↔ Anthropic `/v1/messages`（SSE 与非流式 JSON）** 双向协议转译。

## 支持的认证方式

1. **本机客户端一键导入（`local_import`）**
   - 仅使用插件清单 `local_import_paths` 中经安装/更新确认的路径，桌面端再次展示真实路径并经用户确认后，直接读取本机已登录的 **Kiro CLI**（`kiro-cli/data.sqlite3` `auth_kv` 表，自动合并 `kirocli:odic:device-registration`）或 **Kiro IDE**（`~/.aws/sso/cache/kiro-auth-token.json`，自动合并同目录 `<clientIdHash>.json`）；
   - 支持企业 **External IdP**：保留 `client_id`、`token_endpoint` 和 `scopes`，经用户单独确认 IdP 域名后通过表单刷新令牌；
   - 亦可粘贴 Kiro IDE / Kiro CLI / Kiro Account Manager / `kiro2api` 等 JSON；一个 JSON 对象可与其 OIDC 客户端注册 JSON 配对，但一次只能导入一个账号。导入按 `expiresAt` / `expires_at` 按需续期，查询邮箱失败不会丢弃已刷新凭据；
   - 导入是复制凭据，不回写来源客户端。若 Kiro 轮换刷新令牌，来源 CLI / IDE 可能要求重新登录。
2. **AWS Builder ID / IAM Identity Center 设备码（`device_code`）**
   - 自动向 `oidc.{region}.amazonaws.com` 完成 OIDC 客户端动态注册（`/client/register`）与设备授权（`/device_authorization`），轮询 `/token` 并支持 `refresh_token` 自动刷新；
   - 默认支持 AWS Builder ID（`https://view.awsapps.com/start`），也可在高级设置里自定义企业 IAM Identity Center `start_url` 与 AWS 登录区域；OIDC 登录区域与 Kiro API 区域分别保存。
3. **Kiro Portal 浏览器登录（`oauth` / PKCE）**
   - 通过 `https://app.kiro.dev/signin` + 本地 `127.0.0.1:49153` 回调完成 Google / GitHub 社交账号 PKCE 授权，自动换取并刷新令牌。
4. **Kiro API Key（`ksk_...`）**
   - 支持直接填入 `ksk_` 开头的 Kiro API Key，使用 `tokentype: API_KEY` 请求头访问 `management.{region}.kiro.dev` 与 `runtime.{region}.kiro.dev`。

## 核心能力

- **推理协议**：对外声明标准 `anthropic`（`POST /v1/messages`），流式请求经宿主管线零缓冲实时转译为 Anthropic SSE（支持正文、思考内容 `thinking_delta` / `signature_delta` / `redacted_thinking` 及增量 `tool_use`），非流式请求自动聚合为完整 Anthropic Message JSON；借助 `protocol-bridge` 自动支持 OpenAI Chat / Responses / Gemini 入口。
- **前缀缓存保护**：自动剥离 Claude Code 注入的 `x-anthropic-billing-header` 行，确保 Kiro 端提示词缓存稳定命中。
- **动态模型目录与配额**：调用 `ListAvailableModels` / `List-Available-Models` 动态发现账号可用模型（离线回退内置 Claude / Kiro 种子目录），并经 `getUsageLimits` 展示主积分与免费试用额度。
