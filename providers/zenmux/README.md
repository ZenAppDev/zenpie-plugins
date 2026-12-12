# ZenMux (`provider-zenmux`)

ZenMux 模型供应商插件（`slot = "provider"`，`cardinality = "multi"`，`activation = "lazy"`），在 `zenpie` 里运行，界面在「模型供应商」页（插件 ABI 1.0）。

一个插件导出两个 provider，对应两种计费方式。两者各用同名 KeyPool，Key 不混用。插件不替用户切换计费方式：放错池或后缀非法（仅允许 `[A-Za-z0-9_-]`）的 Key 在发请求前被拒绝并标记失效。

| provider id | 计费方式 | 推理 Key 前缀（任一匹配） | 缺省 KeyPool |
| --- | --- | --- | --- |
| `zenmux-builder` | Builder Plan：订阅额度，按 Flows 计 | `sk-subs-`、`sk-ss-v1-` | `provider-zenmux/zenmux-builder` |
| `zenmux-payg` | Pay As You Go：按 token 计费 | `sk-payg-`、`sk-ai-v1-` | `provider-zenmux/zenmux-payg` |

## Capabilities

`provider-zenmux` 实现 `provider` WIT 接口的全部导出：

| 导出 | 行为 |
| --- | --- |
| `list-providers` | 列出上表两个 provider，协议 `openai` + `openai_responses` + `anthropic` + `gemini`，鉴权 `api_key`，并通用声明 `quota_supported: true`、`quota_pool: "zenmux-management"` 及 `extra_pools`（独立 Management Key 池元数据），供宿主与桌面端无硬编码渲染第二把密钥入口 |
| `call` | 网关同协议直通（见下表，接受 `POST` 推理/媒体生成与 `GET /v1/videos/{id}[/content]` 查询）。对话/透传路径请求体与响应体句柄原样交回，流式 SSE 与工具调用不受影响；Gemini 多模态生图在 `/v1/images/*` 上自动转 Vertex `:generateContent` |
| `models` | 合并 `GET https://zenmux.ai/api/v1/models`（带推理 Key）与 `GET https://zenmux.ai/api/frontend/model/available/list`（公开接口，**不发 Key**），保留对话模型、同协议透传模型（`embeddings`、`rerank`、`systemone`）以及生图/生视频模型（`images`、`videos` 与多模态图像模型如 `google/gemini-nano-banana-3`），附带 `supported_apis`、`protocols`、`preferred_api`、`preferred_protocol`、`limit`、归一化 `capabilities`（含 `output_modalities` 与 `output.{text,image,video}`），PAYG 额外附带统一 USD/M token `cost`；前端详情不可用时自动降级到 `/api/v1/models` |
| `quota` | 用独立管理 Key（`sk-mg-v1-` 或 `sk-mgmt-`，存放在 KeyPool `zenmux-management`）查 Builder 订阅额度（`GET /api/v1/management/subscription/detail`）或 PAYG 余额（`GET /api/v1/management/payg/balance`），输出 ZenPie 归一化视图；未配置管理 Key 时返回可操作提示（宿主归类为 `unconfigured`），不影响推理 |
| `authorize` / `finish` / `refresh` | 不支持（`unsupported`）：纯 API Key，凭据由宿主 KeyPool 管理 |
| `ui-decl` | `form_settings` 说明页 + `zenpie-decl 1.1` `config_schema`（通过 `FieldKind::Secret` 声明 `zenmux-builder`、`zenmux-payg`、`zenmux-management` 三个加密 KeyPool）、`StatusView` 与 `test_connection` 动作 |

### 网关入口与上游

| 网关路径 | 协议 | ZenMux 上游 |
| --- | --- | --- |
| `/v1/chat/completions` | `openai` | `https://zenmux.ai/api/v1/chat/completions` |
| `/v1/responses` | `openai_responses` | `https://zenmux.ai/api/v1/responses` |
| `/v1/messages` | `anthropic` | `https://zenmux.ai/api/anthropic/v1/messages` |
| `/v1/embeddings` | `embeddings` | `https://zenmux.ai/api/v1/embeddings` |
| `/v1/rerank` | `rerank` | `https://zenmux.ai/api/v1/rerank` |
| `/v1/systemone` | `systemone` | `https://zenmux.ai/api/v1/systemone` |
| `/v1/images/generations` / `/v1/images/edits` | `images` / `gemini` | Gemini 多模态图像模型（如 `google/gemini-nano-banana-3`）自动转为 Vertex `:generateContent` 并返回 OpenAI 生图 JSON；其余模型透传 `https://zenmux.ai/api/v1/images/*` |
| `/v1/videos` / `/v1/videos/{id}[/content]` | `videos` | `https://zenmux.ai/api/v1/videos[/{id}[/content]]` |
| `/v1beta/models/{vendor}/{model}:generateContent` | `gemini` | `https://zenmux.ai/api/vertex-ai/v1/publishers/{vendor}/models/{model}:generateContent` |
| `/v1beta/models/{vendor}/{model}:streamGenerateContent[?alt=sse]` | `gemini` | `https://zenmux.ai/api/vertex-ai/v1/publishers/{vendor}/models/{model}:streamGenerateContent[?alt=sse]` |

- Gemini 入口同时接受 `/v1/models/{vendor}/{model}:{action}`、`/v1/publishers/{vendor}/models/{model}:{action}` 以及 `%2F` 编码的模型斜杠；`{vendor}` 与 `{model}` 仅允许 `[A-Za-z0-9._-]` 且拒绝 `.` / `..`。`streamGenerateContent` 仅在客户端显式带了 `alt=sse` 时保留 `?alt=sse`，`key=` 等其余查询参数一律剥离。
- 其它路径、非白名单 HTTP 方法、或缺少 `vendor/` 前缀的 Gemini 模型名一律返回 `invalid-input`，不向未知地址发请求。
- **请求头与原生 UA 透传**：转发前仅去掉客户端带来的凭据头（`authorization`、`x-api-key`、`x-goog-api-key`、`proxy-authorization`、`cookie`）与宿主保留/逐跳头（`host`、`content-length`、`transfer-encoding`、`connection`、`upgrade`、`te`、`trailer`、`keep-alive`），再挂上池里的 Key：`Authorization: Bearer <key>`（包括 Gemini / Vertex AI 上游）。客户端自带的 `User-Agent` 及 `anthropic-beta`、`openai-beta`、`x-goog-api-client` 等原生 Agent 请求头**原样透传**，插件从不改写或私自注入 `User-Agent`。Messages 请求缺 `anthropic-version` 时补 `2023-06-01`。
- 上游的状态码、响应头、响应体原样交回网关，是否换下一个候选由网关决定。

### 家族推荐协议（`models` 输出）

与 `magpie-zenmux` 保持一致，在模型端点声明的 `supported_apis` 中按家族命名规律选出 `preferred_api`：

- `google/gemini-*` → 优先 `gemini`
- `anthropic/claude-*`、`minimax/minimax-m3` 及以上 → 优先 `messages`（`anthropic`）
- `openai/(gpt|chatgpt|codex|chat)-*`、`openai/o{N}` → 优先 `responses`（`openai_responses`）
- 其它（含国产开源模型、`google/gemma-*`）→ 优先 `chat.completions`（`openai`）

### Key 健康判定

上游每次应答后，插件按 ZenMux 错误码表向宿主 KeyPool 回报这次用的 Key：

| 上游应答 | 含义 | 回报 | 效果 |
| --- | --- | --- | --- |
| 其它 2xx / 4xx（`400`、`404 model_not_available`、推理接口 `422` 等） | 请求本身的问题 | `ok` | Key 保持健康 |
| `429 rate_limit` | 瞬时限流 | `rate-limited` + `Retry-After` | 仅记录限流指标，不拉黑 Key（若响应体确认为额度耗尽则由网关触发冷却） |
| `402`（`quote_exceeded` / `reject_no_credit` / `insufficient_credit`） | 订阅额度或余额用完 | `quota-exhausted` | 冷却，时长按宿主退避（15 s → 300 s）；下一次请求用池里下一把 Key |
| `401`，或推理接口 `403` 且 `error.type = access_denied` | Key 无效或被吊销 | `unauthorized` | 立即摘除 |
| 推理接口 `403 safety_check_failed`，或看不出类型 | 内容被安全策略拦截 | `ok` | 与 Key 无关 |
| 管理接口 `401` / `403` | 管理 Key 无效或无权访问 | `unauthorized` | 立即摘除 |
| 管理接口 `422` | 管理接口限流 | `rate-limited` + `Retry-After` | 保留 `Retry-After` 返回重试提示，不拉黑管理 Key |
| `5xx` 或传输层超时 / 连不上 | 上游故障 | `transient-error` | 允许重试，不拉黑 Key |

`call` 只在 `403` 时读响应体（为了区分两种含义，上限 64 KiB，读完原样装回）；其它状态码的响应体不经过插件。

## Configuration

凭据全部在宿主的 KeyPool 里管理：

1. 在 ZenMux 控制台创建 API Key。Builder Plan 的 Key 以 `sk-subs-` 或 `sk-ss-v1-` 开头，PAYG 的 Key 以 `sk-payg-` 或 `sk-ai-v1-` 开头。
2. 在「模型供应商」打开对应的 provider，把 Key 加进它的 KeyPool（`provider-zenmux/zenmux-builder` 或 `provider-zenmux/zenmux-payg`）。一个池可放多把 Key，调度策略（`random` / `round_robin` / `failover`）在 KeyPool 设置里选。
3. 在 `router-core` 里把路由指向这个 provider（示例见下）。
4. （可选，只为了查用量/额度）在 [ZenMux Management API Key 控制台](https://zenmux.ai/platform/management) 创建个人管理 Key（`sk-mg-v1-` 或 `sk-mgmt-` 开头），通过桌面端供应商卡片的「配额 Key」或插件检查器加入独立 KeyPool `provider-zenmux/zenmux-management`（在 `list-providers` 的 `quota_pool`/`extra_pools` 与 `ui-decl` 的 `config_schema` 中通用声明）。不配管理 Key 完全不影响推理。
5. （可选）在插件 `default` 模块设置里配置按计费方式的模型白名单（不配置时 `models` 返回全部可用对话模型）：

```json
{
  "builder": { "models": ["anthropic/claude-sonnet-4.5", "google/gemini-2.5-pro"] },
  "payg": { "models": ["openai/gpt-5.3-codex"] }
}
```

`router-core` 设置（模块 `default`）示例：

```json
{
  "routes": [
    {"name": "sonnet", "strategy": "failover", "candidates": [
      {"plugin": "provider-zenmux", "provider": "zenmux-builder", "model": "anthropic/claude-sonnet-4.5", "protocol": "openai"},
      {"plugin": "provider-zenmux", "provider": "zenmux-builder", "model": "anthropic/claude-sonnet-4.5", "protocol": "anthropic"},
      {"plugin": "provider-zenmux", "provider": "zenmux-payg", "model": "anthropic/claude-sonnet-4.5", "protocol": "openai"},
      {"plugin": "provider-zenmux", "provider": "zenmux-payg", "model": "anthropic/claude-sonnet-4.5", "protocol": "anthropic"}
    ]},
    {"name": "gemini-pro", "strategy": "failover", "candidates": [
      {"plugin": "provider-zenmux", "provider": "zenmux-builder", "model": "google/gemini-2.5-pro", "protocol": "gemini"},
      {"plugin": "provider-zenmux", "provider": "zenmux-payg", "model": "google/gemini-2.5-pro", "protocol": "gemini"}
    ]}
  ],
  "aliases": {"claude-sonnet-4.5": "sonnet"}
}
```

- 候选不写 `protocol` 时只接 OpenAI 协议的请求；要接 Anthropic `/v1/messages` 或 Gemini `/v1beta/models/...`，按上面为对应 `protocol` 写候选。
- 候选写了 `model` 就把请求里的模型名（OpenAI/Anthropic 在请求体，Gemini 在路径里）换成它；不写则原样转发客户端给的模型名。ZenMux 的模型名是 `厂商/模型`，如 `openai/gpt-5`、`anthropic/claude-sonnet-4.5`、`google/gemini-2.5-pro`。
- 候选可以写 `"pool": "<其它池名>"`，让这条路由用另一个 KeyPool（Key 仍须属于该 provider 的计费方式），适合给团队或项目单独分 Key。
- 排在前面的候选不可用时由网关顺延：Builder 的 Key 额度用完（`402`）后会进入冷却，之后的请求自动落到排在后面的 PAYG 候选。
- 客户端照常调用网关：`model` 填路由组名或别名，鉴权用 ZenPie 网关自己的 Key。

`quota` 的输出（对应 ZenPie `ProviderQuotaSnapshot` 契约，经 `GET /api/v1/providers/quota` 展示在桌面端「配额与用量」页）：

- Builder（`GET https://zenmux.ai/api/v1/management/subscription/detail`）：`{plan, label, tier, account_status, healthy, warning?, expires_at, effective_usd_per_flow, unit: "Flows", windows: [{name, used, limit, usage_percent, resets_at, remaining_resets?}]}`，窗口为 5 小时 / 7 天 / 本月（月度上限 > 0 时显示）。
- PAYG（`GET https://zenmux.ai/api/v1/management/payg/balance`）：`{plan, label, currency: "usd", balance, display, top_up, bonus, healthy?, warning?, windows: []}`（余额为负时自动标记 `healthy: false` 与透支提示）。

## Capabilities & Safety

| 清单字段 | 值 | 原因 |
| --- | --- | --- |
| `http_allow_hosts` | `["zenmux.ai"]` | 推理、模型列表与详情、额度查询都在这一个主机上；宿主只放行 HTTPS |
| `use_slots` | `[]` | 不需要经能力总线调用其它插件 |
| `storage` | `false` | 不落盘：Key 在宿主 KeyPool 里，插件无状态 |
| `agent_paths` / `probe_binaries` | `[]` | 不读本机文件 |
| `limits.call_timeout_ms` | `600000` | 与网关给单次请求的预算一致；宿主按自己的硬上限钳制 |

- 推理 Key 只发往 `zenmux.ai` 的推理与 `/api/v1/models` 接口，且只放在 `Authorization` 头里；前端公开目录接口 `/api/frontend/model/available/list` 不带任何鉴权头；客户端带来的网关 Key（请求头与查询串）绝不透传上游。
- 插件只代理上表固定白名单路径与对应方法（`POST` 及 `GET /v1/videos/{id}[/content]`），上游主机不开放配置。

## 已知边界

- 对话与透传路径做同协议零拷贝直通（不做跨协议对话转换）；生图端点 `/v1/images/generations` 与 `/v1/images/edits` 会自动为 Gemini 多模态生图模型转换 Vertex `:generateContent`。
- `list-providers`、`models` 与 `quota` 已与 ZenPie 管理面和桌面端完整对接；未配置 `zenmux-management` 管理 Key 时 `quota` 返回 `invalid-input` / `needs-reauth`（宿主归类为 `unconfigured`），不阻断推理。
- 没有「每池并发上限」：Builder Plan 的上游限速为 10–15 RPM，超限表现为 `429` 冷却 5 秒；需要更平稳时在池里多放几把 Key。
- 已支持生图与生视频模型分类上报及生图/视频标准端点调用（含 Gemini Nano Banana 多模态生图转换）。

## 构建与测试

```bash
cargo test -p provider-zenmux      # 原生单测 + 真实 plugin.wasm 的端到端测试（测试内自动交叉编译，需要 wasm32-unknown-unknown）
cargo xtask build                  # 编译 Core Wasm → providers/zenmux/plugin.wasm
cargo xtask check                  # Stage 0 清单 + Stage 4 wasmi 校验 + 图标守门
cargo xtask pack --out dist        # provider-zenmux-<version>.zenpie-plugin
```

`tests/wasm.rs` 与 `tests/wasm_media.rs` 把真实的 `plugin.wasm` 放进 `zenpie-host` 的 wasmi 运行时，注入假的 HTTP 传输、内存设置和真实的 KeyPool，覆盖 OpenAI Chat / Responses、Anthropic Messages、Gemini/Vertex 路径重写、生图/生视频分类与 Nano Banana 多模态生图转换、原生 `User-Agent` 透传、句柄直通、Key 健康判定、冷却与恢复、双源 `models` 合并与白名单，以及管理接口 `quota`。
