# `provider-codex`（ChatGPT Codex）

这是 ZenPie 的模型供应商插件（`slot = "provider"`，`activation = "lazy"`，见 [plugin.toml](plugin.toml)）。它接的是 ChatGPT 官方的 Codex 后端，用你自己的 ChatGPT Plus、Pro 或 Team 订阅来跑模型，不用另外买按量付费的 API Key。

## 怎么登录

登录走 ChatGPT OAuth，凭据由宿主加密存进 KeyPool `provider-codex/codex`。有两种方式：

1. **设备码登录（推荐）**：插件向 `https://auth.openai.com/api/accounts/deviceauth/usercode` 申请一次性设备码，你在浏览器打开 `https://auth.openai.com/codex/device` 输入设备码确认登录，剩下的换令牌和轮询由插件自己完成。
2. **浏览器账号登录（PKCE）**：工作区没开设备码授权时用这个。浏览器会跳到 `http://localhost:1455/auth/callback`，桌面端会自动监听本地回调；若端口被占用，也可把地址栏完整链接粘回「回填授权码」完成登录。

## 用量信息

能看到 5 小时主窗口、7 天次窗口、代码评审窗口、工作区消费限额（`spend_control.individual_limit`），还有额外 Credits 的剩余额度（含 Credits 抵扣与工作区超额配额健康度判定，以及 Cloudflare 校验拦截诊断）。

## 兼容性与限制

- 自动携带 `codex_cli_rs` 版本头（默认固定稳定版 `0.179.0`）、`session-id`/`thread-id` 缓存键头与 `X-Codex-Routing-Hint`（`X-Codex-Guardian: reviewer` 时自动豁免）；遇到官方 Codex 客户端请求时按对保留 `originator`/`User-Agent` 并升级版本号；授权码换令牌与刷新均携带一致客户端头。
- 通过易失存储 `mem.*` 按账号隔离缓存并回传 `X-Codex-Turn-State` 与 Cloudflare/负载均衡白名单 Cookie（`__oailb`、`__cflb`、`__cf_bm`、`cf_clearance` 等），提升同轮多步工具调用的节点粘性并降低高负载 `529`。
- 自动清洗请求载荷与工具定义：
  - 清洗 `/v1/responses` 与 `/v1/responses/compact` 的 `input[]`（剥离不支持的 `id`/`status`/`item_reference` 与压缩请求中跨厂商明文 `reasoning`、放行无 `call_id` 的独立 `function_call_output`/`custom_tool_call_output` 通知、将残留 `system` 角色转为 `developer`、对超长 `call_id` 做一致性哈希、将孤儿工具输出安全截断至 16 KiB 转为文本，并将 Chat 形态 `input_audio` 规整为 Codex 原生 `audio_url`）；
  - 规整工具与搜索兼容：按 `^[a-zA-Z0-9_.-]+$` 清洗非法工具名并在响应侧（非流式聚合与流式 SSE）将改名声明工具自动还原为客户端原名；为未声明 `strict` 的函数工具默认补 `strict: false` 并对不兼容的 `strict: true`（如 `oneOf` / lookaround 正则）执行 `oneOf -> anyOf` 改写或安全降级；当历史回放 `web_search_call` 且未声明搜索工具时自动注入缓存模式 `web_search`；
  - 补齐 `parallel_tool_calls: true`、`text.verbosity` 与 `reasoning`（映射 `ultra -> max` / `persistent -> disabled`，非 `none` 时补 `summary: "auto"` 与 `include: ["reasoning.encrypted_content"]`），识别 Responses Lite 避免重复拼接提示词，并对 GPT-6.2+ 模型将顶层 `instructions` 下沉至 `input[0]` 以保持 Prompt Cache 命中；
  - 模型目录按上游 `priority` 升序排列，提取 `max_context_window`、`service_tiers` 与 `audio` 模态，提取官方指令时优先采用 `model_messages.instructions_template` 并持久化缓存且支持最长前缀匹配。
- 令牌续期与并发保护：
  - 基于宿主注入时钟 `now-unix-secs` 与 JWT `exp` 在过期前 5 分钟提前主动刷新（`refresh_reason = "proactive_expiry"`），遇到上游 `401` 时自动恢复刷新（`unauthorized_recovery`），并配合宿主 `provider#refresh` 保活接口支持定时续期（`scheduled`）与显式刷新（`forced`）；
  - 刷新请求对齐 `codex-rs`：向 `POST /oauth/token` 发送 JSON 载荷（`client_id`、`grant_type`、`refresh_token`、`refresh_reason`）并携带 `originator`/`user-agent`/`version` 客户端头；
  - 通过宿主 `mem.*` 易失 CAS 单飞锁串行化同账号刷新并在锁内复核缓存，避免并发请求重复消费一次性 `refresh_token`；收到 `needs-reauth` 前会再次校验缓存中的 `refresh_token` 是否已由其他并发请求轮换，防止误删新凭据或误报失效；
  - 仅 OpenAI 永久拒签错误码（如 `refresh_token_reused`/`refresh_token_expired`/`refresh_token_invalidated`/`400 invalid_grant` 或带错误码的 `401`）触发 `needs-reauth`；代理无错误码裸 `401` 与上游 `403`（如 Cloudflare/WAF 风控）均按临时错误处理，不会永久毒化 KeyPool 槽位。
- 上游只收流式请求。客户端要非流式结果时，插件会把流式响应（含 `response.output_item.done` 回填）聚合成一份 JSON 再返回。
- 网关路径、协议和模型同步的定义在 [src/lib.rs](src/lib.rs)，请求规整在 [src/routing.rs](src/routing.rs)，用量窗口的解析在 [src/quota.rs](src/quota.rs)。
