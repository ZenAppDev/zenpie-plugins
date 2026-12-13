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

### 家族推荐协议（`models` 输出）

与 `magpie-zenmux` 保持一致，在模型端点声明的 `supported_apis` 中按家族命名规律选出 `preferred_api`：

- `google/gemini-*` → 优先 `gemini`
- `anthropic/claude-*`、`minimax/minimax-m3` 及以上 → 优先 `messages`（`anthropic`）
- `openai/(gpt|chatgpt|codex|chat)-*`、`openai/o{N}` → 优先 `responses`（`openai_responses`）
- 其它（含国产开源模型、`google/gemma-*`）→ 优先 `chat.completions`（`openai`）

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

## 已知边界

- Gemini 入口同时接受 `/v1/models/{vendor}/{model}:{action}`、`/v1/publishers/{vendor}/models/{model}:{action}` 与 `%2F` 编码的模型斜杠；`{vendor}` / `{model}` 仅允许 `[A-Za-z0-9._-]` 并拒绝 `.` / `..`；`streamGenerateContent` 仅在客户端显式带 `alt=sse` 时保留 `?alt=sse`，`key=` 等其余查询参数一律剥离。
- 对话与透传路径做同协议零拷贝直通（不做跨协议对话转换）；生图端点 `/v1/images/generations` 与 `/v1/images/edits` 会自动为 Gemini 多模态生图模型转换 Vertex `:generateContent`。
- `list-providers`、`models` 与 `quota` 已与 ZenPie 管理面和桌面端完整对接；未配置 `zenmux-management` 管理 Key 时 `quota` 返回 `invalid-input` / `needs-reauth`（宿主归类为 `unconfigured`），不阻断推理。
- 没有「每池并发上限」：Builder Plan 的上游限速为 10–15 RPM，超限表现为 `429` 冷却 5 秒；需要更平稳时在池里多放几把 Key。
- 已支持生图与生视频模型分类上报及生图/视频标准端点调用（含 Gemini Nano Banana 多模态生图转换）。
