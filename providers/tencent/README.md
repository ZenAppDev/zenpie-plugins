# `provider-tencent`（腾讯云 TokenHub）

这是 ZenPie 的模型供应商插件（`slot = "provider"`，`activation = "lazy"`，见 [plugin.toml](plugin.toml)），用于接入腾讯云 TokenHub（国内 `tokenhub.tencentmaas.com` 与国际 `tokenhub-intl.tencentmaas.com`）的 Token Plan 套餐与按量付费渠道。

## 渠道与端点

| Provider ID | 区域 / 计费 | OpenAI / Responses | Anthropic |
| --- | --- | --- | --- |
| `tencent-plan` | 国内 Token Plan（个人/企业） | `https://tokenhub.tencentmaas.com/plan/v3` | `https://tokenhub.tencentmaas.com/plan/anthropic` |
| `tencent-cn` | 国内按量付费 | `https://tokenhub.tencentmaas.com/v1` | `https://tokenhub.tencentmaas.com` |
| `tencent-intl` | 国际按量付费（新加坡） | `https://tokenhub-intl.tencentmaas.com/v1` | `https://tokenhub-intl.tencentmaas.com` |
| `tencent-enterprise-intl` | 国际企业套餐（新加坡） | `https://tokenhub-intl.tencentmaas.com/plan/v3` | `https://tokenhub-intl.tencentmaas.com/plan/anthropic` |

## 怎么配置与拿 Key

- 国内 Token Plan：<https://console.cloud.tencent.com/tokenhub/tokenplan>
- 国内按量付费：<https://console.cloud.tencent.com/tokenhub/apikey>
- 国际站控制台：<https://console.tencentcloud.com/tokenhub/apikey>

每个渠道独立 KeyPool，支持 `/v1/chat/completions`、`/v1/responses`、`/v1/messages`、`/v1/messages/count_tokens` 与 `/v1/embeddings`。模型目录优先请求上游 `/models`，若套餐端点未返回模型则自动回退到内置清单。
