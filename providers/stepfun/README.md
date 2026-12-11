# `provider-stepfun`（阶跃星辰 StepFun）

接入阶跃星辰 StepFun 国内站（`api.stepfun.com`）与国际站（`api.stepfun.ai`）的 Step Plan 与按量付费（PAYG）渠道：

| Provider ID | 区域 | 计费方式 | OpenAI 根地址 | Anthropic 根地址 |
| --- | --- | --- | --- | --- |
| `stepfun-plan-cn` | 国内 | Step Plan | `https://api.stepfun.com/step_plan/v1` | `https://api.stepfun.com/step_plan` |
| `stepfun-cn` | 国内 | 按量付费（PAYG） | `https://api.stepfun.com/v1` | `https://api.stepfun.com` |
| `stepfun-plan-global` | 国际 | Step Plan | `https://api.stepfun.ai/step_plan/v1` | `https://api.stepfun.ai/step_plan` |
| `stepfun-global` | 国际 | 按量付费（PAYG） | `https://api.stepfun.ai/v1` | `https://api.stepfun.ai` |

## 能力说明

- **协议直通**：支持 `/v1/chat/completions`（OpenAI）与 `/v1/messages` / `/v1/messages/count_tokens`（Anthropic），PAYG 额外支持 `/v1/embeddings`；
- **额度与余额查询**：Step Plan 调用 `/step_plan/v1/usage` 汇总 `windows[]` 与 `credit_buckets[]`；PAYG 调用 `/v1/accounts` 汇总 `total_cash_balance` 与 `total_voucher_balance`（CNY `¥` / USD `$`）。

## 权限声明

- `http_allow_hosts`：`api.stepfun.com`、`api.stepfun.ai`
- `storage`：`false`
- `use_slots`：`[]`
