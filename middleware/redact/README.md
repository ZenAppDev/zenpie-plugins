# 隐私信息脱敏（`middleware-redact`）

请求发往上游模型前，把密钥、邮箱、手机号、身份证号、IP、MAC、本机用户名、自定义主机名、自定义敏感词与自定义正则命中的内容替换成占位符或假词，并在收到模型回复（普通 JSON 与 SSE 流式响应）时自动还原，让 AI 工具无感拿到真实值。

## 核心特点

- **覆盖四大对话协议**：Anthropic Messages、OpenAI Chat Completions、OpenAI Responses、Gemini `generateContent` / `streamGenerateContent`（优先读取宿主传入的 `ctx.protocol`，缺省时按请求路径推导）。
- **零原文落盘**：每次请求只为实际命中的值生成加密映射（AES-256-GCM-SIV，绑定 `request_id`）随 `middleware_meta` 传给响应阶段；插件存储只保存本机 HMAC 密钥与自动学到的用户名（通过乐观 CAS 合并，避免并发覆盖）。
- **低开销热路径**：已编译的自定义正则按设置内容缓存复用，重复长文本字段按 HMAC 命中内存缓存，SSE 流式还原采用游标线性扫描。
- **自定义正则保护**：开启自定义正则且存在语法错误或超出大小限制时，直接返回 HTTP 400 拒绝请求（不回显正则原文），防止规则失效导致敏感信息外泄。

## 清单与权限（`plugin.toml`）

- 插件 ID：`middleware-redact`（版本 `0.0.6`，要求宿主 `>= 0.0.6`）
- 槽位：`middleware`（多例模块 `default`）
- 最小权限：`storage = true`（无外网访问权限、无外部命令权限）
- 资源限制：`max_memory_mb = 256`

## 设置项与界面动作

模块 `default` 支持在设置页直接开关全部 10 类识别项，并配置 `hostnames`、`custom_words`、`custom_patterns`（最多 32 条，单条不超过 512 字符）。提供两项界面动作：

- `test_redact`：在本地试跑脱敏与还原，不向任何模型发送数据。
- `clear_known_users`：清空自动学到的本机用户名记录。
