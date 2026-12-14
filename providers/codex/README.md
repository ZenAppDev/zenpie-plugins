# `provider-codex`（ChatGPT Codex）

这是 ZenPie 的模型供应商插件（`slot = "provider"`，`activation = "lazy"`，见 [plugin.toml](plugin.toml)）。它接的是 ChatGPT 官方的 Codex 后端，用你自己的 ChatGPT Plus、Pro 或 Team 订阅来跑模型，不用另外买按量付费的 API Key。

## 怎么登录

登录走 ChatGPT OAuth，凭据由宿主加密存进 KeyPool `provider-codex/codex`。有两种方式：

1. **设备码登录（推荐）**：插件向 `https://auth.openai.com/api/accounts/deviceauth/usercode` 申请一次性设备码，你在浏览器打开 `https://auth.openai.com/codex/device` 输入设备码确认登录，剩下的换令牌和轮询由插件自己完成。
2. **浏览器账号登录（PKCE）**：工作区没开设备码授权时用这个。浏览器会跳到 `http://localhost:1455/auth/callback`，桌面端会自动监听本地回调；若端口被占用，也可把地址栏完整链接粘回「回填授权码」完成登录。

## 用量信息

能看到 5 小时主窗口、7 天次窗口、代码评审窗口，还有额外 Credits 的余额。

## 兼容性与限制

- 自动携带 `codex_cli_rs` 版本头（默认 `0.169.1`）、`session-id`/`thread-id` 缓存键头与 `X-Codex-Routing-Hint`，提升提示词缓存命中率并兼容最新模型。
- 自动清洗 `input[]`（剥离不支持的 `id`/`status`/`item_reference`、将残留 `system` 角色转为 `developer`、对超长 `call_id` 做一致性哈希、将孤儿工具输出转为文本，并缓存上游 `base_instructions`），避免跨工具多轮对话触发 `400`。
- 遇到上游返回 `401` 时，插件会用 `refresh_token` 换新令牌再重试一次。
- 上游只收流式请求。客户端要非流式结果时，插件会把流式响应（含 `response.output_item.done` 回填）聚合成一份 JSON 再返回。
- 网关路径、协议和模型同步的定义在 [src/lib.rs](src/lib.rs)，请求规整在 [src/routing.rs](src/routing.rs)，用量窗口的解析在 [src/quota.rs](src/quota.rs)。
