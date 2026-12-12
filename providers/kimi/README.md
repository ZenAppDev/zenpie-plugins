# `provider-kimi`（Moonshot Kimi）

接入 Moonshot Kimi 开放平台与 Kimi Coding Plan（国内与国际站），同时支持 **Kimi Code OAuth 设备码登录** 与 **API 密钥**：

| Provider ID | 区域 | 计费方式 | 认证方式 | OpenAI 根地址 | Anthropic 根地址 |
| --- | --- | --- | --- | --- | --- |
| `kimi-code-cn` | 国内 | Kimi Coding | OAuth 设备码 / API Key | `https://api.kimi.com/coding/v1` | `https://api.kimi.com/coding` |
| `kimi-code-global` | 国际 | Kimi Coding | OAuth 设备码 / API Key | `https://api.kimi.ai/coding/v1` | `https://api.kimi.ai/coding` |
| `kimi-cn` | 国内 | 按量付费（PAYG） | API Key | `https://api.moonshot.cn/v1` | `https://api.moonshot.cn/anthropic` |
| `kimi-global` | 国际 | 按量付费（PAYG） | API Key | `https://api.moonshot.ai/v1` | `https://api.moonshot.ai/anthropic` |

## 能力说明

- **OAuth 设备码与 API Key 双模式共存**：`kimi-code-cn` / `kimi-code-global` 支持 RFC 8628 设备码登录（对接 `auth.kimi.com` / `auth.kimi.ai`，附带 `X-Msh-*` 设备标识头），遇上游 `401` 自动使用 `refresh_token` 刷新并重试一次；同时完整保留原有 API 密钥零拷贝直通体验。
- **多协议直通**：支持 `/v1/chat/completions`（OpenAI）与 `/v1/messages` / `/v1/messages/count_tokens`（Anthropic），模型目录显式声明 `web_search` 空能力；
- **配额与余额查询**：Kimi Coding 调用 `/coding/v1/usages` 解析 `limits[]`、`usage`、`usages.{limit_5h, limit_7d, limit_month_total, limit_month_code}` 与 `booster_wallet`；Moonshot 按量付费调用 `/v1/users/me/balance`（CNY `¥` / USD `$`）。

## 权限声明与变更说明

- `http_allow_hosts`：`api.moonshot.cn`、`api.moonshot.ai`、`api.kimi.com`、`api.kimi.ai`、`auth.kimi.com`、`auth.kimi.ai`
- `storage`：`true`
- `use_slots`：`[]`

> **v0.0.3 权限变更说明**：为支持 Kimi Code OAuth 设备码登录与令牌自动刷新，新增访问 `auth.kimi.com` 与 `auth.kimi.ai` 域名权限，并启用插件隔离存储 `storage = true`（用于持久化 `X-Msh-Device-Id`、进行中的设备码会话以及刷新后的短期访问令牌缓存）。
