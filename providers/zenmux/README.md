# ZenMux (`provider-zenmux`)

ZenMux 模型供应商插件（`slot = "provider"`，`cardinality = "multi"`，`activation = "lazy"`），在 `zenpied` 里运行，界面聚合在「模型与路由」工作区。需要宿主 `zenpie` v0.3.0 及以上（插件 ABI 1.0）。

一个插件导出两个 provider，对应 ZenMux 的两种计费方式。两者各用同名的 KeyPool，Key 不混用，插件从不替用户切换计费方式：放错池的 Key 在发出任何请求之前就被拒绝并标记失效。

| provider id | 计费方式 | 推理 Key 前缀（任一匹配） | 缺省 KeyPool |
| --- | --- | --- | --- |
| `zenmux-builder` | Builder Plan：订阅额度，按 Flows 计 | `sk-subs-`、`sk-ss-v1-` | `provider-zenmux/zenmux-builder` |
| `zenmux-payg` | Pay As You Go：按 token 计费 | `sk-payg-`、`sk-ai-v1-` | `provider-zenmux/zenmux-payg` |

## Capabilities

`provider-zenmux` 实现 `provider` WIT 接口的全部导出：

| 导出 | 行为 |
| --- | --- |
| `list-providers` | 列出上表两个 provider，协议 `openai` + `anthropic`，鉴权 `api_key` |
| `call` | 网关同协议直通（见下表）。请求体与响应体句柄原样交回，字节不进 Wasm 线性内存，流式 SSE 与工具调用不受影响 |
| `models` | `GET https://zenmux.ai/api/v1/models`，只保留输出模态含 `text` 的对话模型（网关只代理对话协议），模型字段原样保留 |
| `quota` | 用管理 Key 查 Builder 订阅额度或 PAYG 余额，输出归一化视图 |
| `authorize` / `finish` / `refresh` | 不支持（`unsupported`）：纯 API Key，凭据由宿主 KeyPool 管理 |
| `ui-decl` | 只读的 `form_settings` 设置页，说明两种计费方式、KeyPool 与上游地址 |

### 网关入口与上游

| 网关路径 | 协议 | ZenMux 上游 |
| --- | --- | --- |
| `/v1/chat/completions` | `openai` | `https://zenmux.ai/api/v1/chat/completions` |
| `/v1/messages` | `anthropic` | `https://zenmux.ai/api/anthropic/v1/messages` |

其它路径（如 `/v1/responses`、`/v1/models`）一律返回 `invalid-input`，不向未知地址发请求。转发前去掉客户端带来的凭据头（`authorization`、`x-api-key`、`x-goog-api-key`、`cookie`）和宿主保留头，再挂上池里的 Key：`Authorization: Bearer <key>`。Messages 请求缺 `anthropic-version` 时补 `2023-06-01`。上游的状态码、响应头、响应体原样交回网关，是否换下一个候选由网关决定。

### Key 健康判定

上游每次应答后，插件按 ZenMux 错误码表向宿主 KeyPool 回报这次用的 Key：

| 上游应答 | 含义 | 回报 | 效果 |
| --- | --- | --- | --- |
| 其它 2xx / 4xx（`400`、`404 model_not_available`、`422` 等） | 请求本身的问题 | `ok` | Key 保持健康 |
| `429 rate_limit` | 限流 | `rate-limited` + `Retry-After` | 冷却；没有 `Retry-After` 时固定 5 秒（Builder 限速只有 10–15 RPM，很快恢复） |
| `402`（`quote_exceeded` / `reject_no_credit` / `insufficient_credit`） | 订阅额度或余额用完 | `rate-limited` | 冷却，时长按宿主退避（15 s → 300 s）；下一次请求用池里下一把 Key |
| `401`，或 `403` 且 `error.type = access_denied` | Key 无效或被吊销 | `unauthorized` | 立即摘除 |
| `403 safety_check_failed`，或看不出类型 | 内容被安全策略拦截 | `ok` | 与 Key 无关 |
| `5xx` | 上游故障 | `transient-error` | 冷却，时长按宿主退避 |
| 传输层超时 / 连不上 | — | `transient-error` | 冷却，时长按宿主退避 |

`call` 只在 `403` 时读响应体（为了区分两种含义，上限 64 KiB，读完原样装回）；其它状态码的响应体不经过插件。

## Configuration

插件没有模块设置，凭据全部在宿主的 KeyPool 里管理：

1. 在 ZenMux 控制台创建 API Key。Builder Plan 的 Key 以 `sk-subs-` 或 `sk-ss-v1-` 开头，PAYG 的 Key 以 `sk-payg-` 或 `sk-ai-v1-` 开头。
2. 在「模型与路由」打开对应的 provider，把 Key 加进它的 KeyPool（`provider-zenmux/zenmux-builder` 或 `provider-zenmux/zenmux-payg`）。一个池可以放多把 Key，调度策略（`random` / `round_robin` / `failover`）在 KeyPool 设置里选。
3. 在 `router-core` 里把路由指向这个 provider（示例见下）。
4. （可选，只为了查额度）把管理 Key（`sk-mgmt-` 开头）加进 KeyPool `provider-zenmux/zenmux-management`。不配不影响推理。

`router-core` 设置（模块 `default`）示例：

```json
{
  "routes": [
    {"name": "sonnet", "strategy": "failover", "candidates": [
      {"plugin": "provider-zenmux", "provider": "zenmux-builder", "model": "anthropic/claude-sonnet-4.5", "protocol": "openai"},
      {"plugin": "provider-zenmux", "provider": "zenmux-builder", "model": "anthropic/claude-sonnet-4.5", "protocol": "anthropic"},
      {"plugin": "provider-zenmux", "provider": "zenmux-payg", "model": "anthropic/claude-sonnet-4.5", "protocol": "openai"},
      {"plugin": "provider-zenmux", "provider": "zenmux-payg", "model": "anthropic/claude-sonnet-4.5", "protocol": "anthropic"}
    ]}
  ],
  "aliases": {"claude-sonnet-4.5": "sonnet"}
}
```

- 候选不写 `protocol` 时只接 OpenAI 协议的请求；要同时接 `/v1/messages`，需要像上面那样为 `anthropic` 协议各写一条候选。
- 候选写了 `model` 就把请求里的模型名换成它；不写则原样转发客户端给的模型名。ZenMux 的模型名是 `厂商/模型`，如 `openai/gpt-5`、`anthropic/claude-sonnet-4.5`。
- 候选可以写 `"pool": "<其它池名>"`，让这条路由用另一个 KeyPool（Key 仍须属于该 provider 的计费方式），适合给团队或项目单独分 Key。
- 排在前面的候选不可用时由网关顺延：Builder 的 Key 额度用完（`402`）后会进入冷却，之后的请求自动落到排在后面的 PAYG 候选。
- 客户端照常调用网关：`model` 填路由组名或别名，鉴权用 ZenPie 网关自己的 Key。

`quota` 的输出（宿主界面接线后可查看）：

- Builder：`{plan, label, tier, account_status, expires_at, unit: "Flows", windows: [{name, used, limit, resets_at}]}`，窗口为 5 小时 / 7 天 / 本月。
- PAYG：`{plan, label, currency, balance, top_up, bonus, windows: []}`。

## Capabilities & Safety

| 清单字段 | 值 | 原因 |
| --- | --- | --- |
| `http_allow_hosts` | `["zenmux.ai"]` | 推理、模型列表、额度查询都在这一个主机上；宿主只放行 HTTPS |
| `use_slots` | `[]` | 不需要经能力总线调用其它插件 |
| `storage` | `false` | 不落盘：Key 在宿主 KeyPool 里，插件无状态 |
| `agent_paths` / `probe_binaries` | `[]` | 不读本机文件 |
| `limits.call_timeout_ms` | `600000` | 与网关给单次请求的预算一致；宿主按自己的硬上限钳制 |

- Key 只发往 `zenmux.ai`，且只放在 `Authorization` 头里；客户端带来的网关 Key 不会透传上游。
- 插件只代理上表两个固定路径，上游地址不开放配置。

## 已知边界

- 网关目前只有 OpenAI Chat Completions 与 Anthropic Messages 两个入口，没有 Responses / Gemini 入口；插件不做协议转换，只支持其中一种协议的模型要选对入口。
- `list-providers` / `models` / `quota` 已导出，但宿主界面尚未调用它们。
- 没有「每池并发上限」：Builder Plan 的上游限速为 10–15 RPM，超限表现为 `429` 冷却 5 秒；需要更平稳时在池里多放几把 Key。
- 图像、视频、Embedding 等非对话模型网关没有入口，`models` 不列出它们。

## 构建与测试

```bash
cargo test -p provider-zenmux      # 原生单测 + 真实 plugin.wasm 的端到端测试（测试内自动交叉编译，需要 wasm32-unknown-unknown）
cargo xtask build                  # 编译 Core Wasm → providers/zenmux/plugin.wasm
cargo xtask check                  # Stage 0 清单 + Stage 4 wasmi 校验 + 图标守门
cargo xtask pack --out dist        # provider-zenmux-<version>.zenpie-plugin
```

`tests/wasm.rs` 把真实的 `plugin.wasm` 放进 `zenpie-host` 的 wasmi 运行时，注入假的 HTTP 传输和真实的 KeyPool，覆盖路由、请求头、句柄直通、Key 健康判定、冷却与恢复、`models` 与 `quota`。
