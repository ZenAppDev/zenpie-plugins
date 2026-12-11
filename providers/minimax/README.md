# MiniMax (`provider-minimax`)

MiniMax 模型供应商插件（`slot = "provider"`，`cardinality = "multi"`，`activation = "lazy"`），在 `zenpie` 里运行，界面聚合在「模型与路由」工作区（插件 ABI 1.0）。

支持 **国际站（Global）** 与 **国内站（China）** 区域选择，按量付费（Pay As You Go）与编程 / Token 套餐（Coding Plan，`sk-cp-`）Key 共用各自站点的接口地址：

| provider id | 区域 | 默认上游主机 | 缺省 KeyPool | 控制台 |
| --- | --- | --- | --- | --- |
| `minimax` | 国际站（`global`） | `api.minimax.io` | `provider-minimax/minimax` | `https://platform.minimax.io` |
| `minimax-cn` | 国内站（`cn`） | `api.minimaxi.com`（可选 `api.minimax.cn`） | `provider-minimax/minimax-cn` | `https://platform.minimaxi.com` |

国际站与国内站账号彼此独立，Key 互不通用；同一站点内按量付费 Key 与 `sk-cp-` 编程套餐 Key 均可直接放进该站点的 KeyPool，MiniMax 服务端按 Key 自动计费。

## Capabilities

`provider-minimax` 实现 `provider` WIT 接口的全部导出：

| 导出 | 行为 |
| --- | --- |
| `list-providers` | 按模块设置里的 `region` 列出当前启用的站点（默认同时导出 `minimax` 与 `minimax-cn`），协议 `openai` + `openai_responses` + `anthropic`，鉴权 `api_key`，声明 `quota_supported: true` |
| `call` | 网关同协议零拷贝直通（对话/透传路径仅接受 `POST`），并支持规范媒体路径 `POST /v1/images/generations`、`POST /v1/images/edits`、`POST /v1/videos`、`GET /v1/videos/{id}` 与 `GET /v1/videos/{id}/content`（零拷贝 `BodyHandle` 流式下载） |
| `models` | 实时调用 `GET https://{host}/v1/models`，仅过滤纯语音/音乐模型（`speech-*`/`music-*`/`t2a-*`），包含并识别生图模型（`image-01`）与海螺视频模型（`MiniMax-Hailuo-02`、`T2V-01`、`I2V-01`），保留透传模型（如 `embo-01`）并显式声明 `web_search` 空能力，支持按站点白名单 |
| `quota` | 直接使用站点 KeyPool 里的推理 Key 查询 `GET https://{host}/v1/token_plan/remains`（无需额外管理 Key），输出 ZenPie 统一配额视图（5 小时滚动窗口、7 天窗口、视频等独立计数桶）；按量付费 Key 被该端点拒绝时保持 Key 健康并返回 `unsupported` |
| `authorize` / `finish` / `refresh` | 不支持（`unsupported`）：纯 API Key，凭据由宿主 KeyPool 管理 |
| `ui-decl` | `form_settings` 声明式设置页（含 `zenpie-decl 1.1` `config_schema`、`StatusView` 与 `test_connection` 动作），展示当前区域模式、国内站主机、各站点 KeyPool 与网关端点映射 |

### 网关入口与上游

| 网关路径 | 协议 | MiniMax 上游（`{host}` 按站点选择） |
| --- | --- | --- |
| `/v1/chat/completions` | `openai` | `https://{host}/v1/chat/completions` |
| `/v1/responses` | `openai_responses` | `https://{host}/v1/responses` |
| `/v1/messages` | `anthropic` | `https://{host}/anthropic/v1/messages` |
| `/v1/messages/count_tokens` | `anthropic` | `https://{host}/anthropic/v1/messages/count_tokens` |
| `/v1/embeddings` | `embeddings` | `https://{host}/v1/embeddings` |
| `/v1/rerank` | `rerank` | `https://{host}/v1/rerank` |
| `/v1/systemone` | `systemone` | `https://{host}/v1/systemone` |
| `POST /v1/images/generations` / `/v1/images/edits` | `images` | `https://{host}/v1/image_generation` |
| `POST /v1/videos` | `videos` | `https://{host}/v1/video_generation` |
| `GET /v1/videos/{id}` | `videos` | `https://{host}/v1/query/video_generation?task_id={id}` + `/v1/files/retrieve` |
| `GET /v1/videos/{id}/content` | `videos` | 解析 `file.download_url` 后零拷贝流式拉取 |

- 其它路径、含未知查询串 / `#` 片段的路径或非 `POST` 方法一律返回 `invalid-input`，不向未知地址发请求。
- **请求头与原生 UA 透传**：转发前仅剥离客户端自带凭据头（`authorization`、`x-api-key`、`x-goog-api-key`、`api-key`、`proxy-authorization`、`cookie`）与宿主保留 / 逐跳头（`host`、`content-length`、`transfer-encoding`、`connection`、`upgrade`、`te`、`trailer`、`keep-alive`），再挂上 `Authorization: Bearer <key>`。客户端自带的 `User-Agent` 及 `anthropic-beta`、`openai-beta`、`x-stainless-*` 等原生 Agent 头**原样透传**，插件从不改写或私自注入 `User-Agent`。Anthropic 路径缺 `anthropic-version` 时补 `2023-06-01`。
- 上游状态码、响应头与响应体原样交回网关，是否跨源回退由网关决定。

### Key 健康判定

| 上游应答 | 含义 | 回报 | 效果 |
| --- | --- | --- | --- |
| 其它 2xx / 4xx（`400`、`404` 等） | 请求本身的问题 | `ok` | Key 保持健康 |
| `429` 或 `base_resp` `1002` / `2045` / `1039`（瞬时限流） | 频率或并发限流 | `rate-limited` + `Retry-After` | 仅记录指标，不拉黑 Key（由网关检查响应体或重试） |
| `402` 或 `1008` / `2056` / `insufficient_balance_error` | 余额不足或套餐额度已用尽 | `quota-exhausted` | 冷却，让池内下一把 Key 接手 |
| `401`，或 `403` 含 `1004` / `2049` / `authorized_error` / `authentication_error` / `permission_error` / `access_denied` | Key 无效或放错国际 / 国内站点 | `unauthorized` | 立即摘除 |
| 推理接口 `403` 含 `1026` / `1027` / `safety_check_failed` 或无法识别 | 内容安全审核拦截 | `ok` | 与 Key 健康无关，不误摘 |
| `quota` 端点对按量付费 Key（非 `sk-cp-`）返回 `2049` / `1004` | 按量付费 Key 无编程套餐窗口 | `ok` + `unsupported` | 保持推理 Key 健康，不误摘 |
| `5xx` 或传输层超时 / 不可达 | 上游暂时性故障 | `transient-error` | 允许重试，不拉黑 Key |

## Configuration

### 1. 区域选择（国内站 / 国际站）

在插件模块 `default` 设置中选择区域：

```json
{
  "region": "both",
  "cn_host": "api.minimaxi.com"
}
```

- `region`：
  - `"both"`（默认）：同时导出 `minimax`（国际站 `api.minimax.io`）与 `minimax-cn`（国内站 `api.minimaxi.com` / `api.minimax.cn`）；
  - `"cn"`（也接受 `"china"` / `"domestic"`）：仅启用国内站；此时即使路由写成 `provider = "minimax"` 也会自动走国内站主机并默认使用 `minimax-cn` KeyPool（除非 `cred.pool` 显式指定其它池）；
  - `"global"`（也接受 `"international"` / `"intl"`）：仅启用国际站，拒绝 `minimax-cn`。
- `cn_host`（可选）：国内站域名，默认 `"api.minimaxi.com"`，也支持 `"api.minimax.cn"`；其它域名一律拒绝以防 Key 泄露。
- 可选按站点模型白名单（未配置时返回全部对话模型）：

```json
{
  "region": "cn",
  "cn_host": "api.minimaxi.com",
  "minimax-cn": { "models": ["MiniMax-M4", "MiniMax-M3.1-Flash", "MiniMax-M3", "MiniMax-M2.7"] }
}
```

### 2. KeyPool 与 `router-core` 配置

1. 在控制台创建 API Key（国际站 `https://platform.minimax.io/user-center/basic-information/interface-key` 或国内站 `https://platform.minimaxi.com/user-center/basic-information/interface-key`；编程套餐 Key 以 `sk-cp-` 开头）。
2. 把 Key 加进对应站点的 KeyPool（`provider-minimax/minimax` 或 `provider-minimax/minimax-cn`）。同一池可放多把 Key，由宿主按 `failover` / `round_robin` / `random` 调度。
3. 在 `router-core` 中指向对应站点（示例）：

```json
{
  "routes": [
    {"name": "minimax-m4", "strategy": "failover", "candidates": [
      {"plugin": "provider-minimax", "provider": "minimax-cn", "model": "MiniMax-M4", "protocols": ["anthropic", "openai", "openai_responses"]},
      {"plugin": "provider-minimax", "provider": "minimax", "model": "MiniMax-M4", "protocols": ["anthropic", "openai", "openai_responses"]}
    ]}
  ],
  "aliases": {"MiniMax-M4": "minimax-m4"}
}
```

### 3. `quota` 统一输出

对编程 / Token 套餐 Key（`sk-cp-`），`provider.quota` 返回 ZenPie 统一配额视图：

```json
{
  "plan": "minimax-cn",
  "label": "MiniMax (China)",
  "region": "cn",
  "tier": "coding_plan",
  "healthy": true,
  "windows": [
    {
      "name": "5 hours",
      "bucket": "general",
      "used": null,
      "limit": null,
      "usage_percent": 25.0,
      "remaining_percent": 75.0,
      "resets_at": "2026-12-09T10:00:00Z",
      "span_secs": 18000,
      "status": 1,
      "aside": false
    }
  ]
}
```

## Capabilities & Safety

| 清单字段 | 值 | 原因 |
| --- | --- | --- |
| `http_allow_hosts` | `["api.minimax.io", "api.minimaxi.com", "api.minimax.cn", "public-cdn-video-data-algeng.oss-cn-wulanchabu.aliyuncs.com", "public-cdn-video-data-algeng-us.oss-us-east-1.aliyuncs.com"]` | MiniMax 国际站/国内站官方 API 主机及海螺视频官方 CDN 下载主机（CDN 下载请求不携带 API Key）；宿主仅放行 HTTPS |
| `use_slots` | `[]` | 不跨槽位调用其它插件 |
| `storage` | `false` | 不落盘：Key 全部由宿主 KeyPool 加密托管 |
| `agent_paths` / `probe_binaries` | `[]` | 不访问本机文件或进程 |
| `limits.call_timeout_ms` | `600000` | 与网关单次流式推理预算一致 |

## 构建与测试

```bash
cargo fmt -p provider-minimax -- --check
cargo clippy -p provider-minimax --all-targets -- -D warnings
cargo clippy -p provider-minimax --target wasm32-unknown-unknown -- -D warnings
cargo test -p provider-minimax
cargo build --release --target wasm32-unknown-unknown -p provider-minimax
cargo xtask check
```
