# `provider-baidu`（百度千帆 Baidu Qianfan）

这是 ZenPie 的模型供应商插件（`slot = "provider"`，`activation = "lazy"`，见 [plugin.toml](plugin.toml)），用于接入百度千帆（`qianfan.baidubce.com`）的 Token Plan 个人版、Token Plan 企业版与 v2 按量付费三个独立渠道。

## 渠道与端点

| Provider ID | 说明 | OpenAI / Responses 根地址 | Anthropic 根地址 | 模型列表 |
| --- | --- | --- | --- | --- |
| `baidu-qianfan-personal` | Token Plan 个人版 | `https://qianfan.baidubce.com/v2/tokenplan/personal` | `https://qianfan.baidubce.com/anthropic/tokenplan/personal` | 内置套餐模型清单 |
| `baidu-qianfan-team` | Token Plan 企业版 | `https://qianfan.baidubce.com/v2/tokenplan/team` | `https://qianfan.baidubce.com/anthropic/tokenplan/team` | 内置企业套餐清单 |
| `baidu-qianfan` | 按量付费（v2） | `https://qianfan.baidubce.com/v2` | `https://qianfan.baidubce.com/anthropic` | 动态拉取 `/v2/models` |

三个渠道各自拥有独立的 KeyPool，互不串账；逻辑别名 `baidu`、`qianfan`、`qianfan-token-plan` 指向默认渠道。

## 怎么配置与拿 Key

- Token Plan 密钥：<https://console.bce.baidu.com/qianfan/resource/token-plan>
- 按量付费 API Key：<https://console.bce.baidu.com/iam/#/iam/apikey/list>

在设置页对应渠道填入 API Key 即可；支持 `/v1/chat/completions`、`/v1/responses`、`/v1/messages`、`/v1/messages/count_tokens`、`/v1/embeddings` 与 `/v1/rerank`。

## 限制与原因

- 千帆 Token Plan 端点本身不提供 `/models` 列表（上游返回 `404`），插件直接返回官方套餐文档模型清单，并支持通过 `models` 白名单裁剪。
- 千帆未开放统一账户余额/配额 API，`quota` 返回 `unsupported`。
