# `provider-kimi`（Moonshot Kimi）

接入 Moonshot Kimi 开放平台与 Kimi Coding Plan（国内与国际站）：

| Provider ID | 区域 | 计费方式 | OpenAI 根地址 | Anthropic 根地址 |
| --- | --- | --- | --- | --- |
| `kimi-code-cn` | 国内 | Kimi Coding | `https://api.kimi.com/coding/v1` | `https://api.kimi.com/coding` |
| `kimi-code-global` | 国际 | Kimi Coding | `https://api.kimi.ai/coding/v1` | `https://api.kimi.ai/coding` |
| `kimi-cn` | 国内 | 按量付费（PAYG） | `https://api.moonshot.cn/v1` | `https://api.moonshot.cn/anthropic` |
| `kimi-global` | 国际 | 按量付费（PAYG） | `https://api.moonshot.ai/v1` | `https://api.moonshot.ai/anthropic` |

## 能力说明

- **多协议直通**：支持 `/v1/chat/completions`（OpenAI）与 `/v1/messages` / `/v1/messages/count_tokens`（Anthropic），模型目录显式声明 `web_search` 空能力；
- **配额与余额查询**：Kimi Coding 调用 `/coding/v1/usages` 解析 `limits[]`、`usage`、`usages.{limit_5h, limit_7d, limit_month_total, limit_month_code}` 与 `booster_wallet`；Moonshot 按量付费调用 `/v1/users/me/balance`（CNY `¥` / USD `$`）。

## 权限声明

- `http_allow_hosts`：`api.moonshot.cn`、`api.moonshot.ai`、`api.kimi.com`、`api.kimi.ai`
- `storage`：`false`
- `use_slots`：`[]`
