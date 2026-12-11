# provider-glm

智谱 **GLM（国内 BigModel `open.bigmodel.cn`）** 与 **Z.ai（国际 `api.z.ai`）** 的 ZenPie 供应商插件（`provider` 多例槽位，纯 Rust 零 C 依赖，`#![forbid(unsafe_code)]`，`wasm32-unknown-unknown` 目标，ABI 1.0）。

## 核心特性

1. **国内（CN）与国际（Global）区域选择**：通过模块设置 `default` 的 `region`（`cn` / `global` / `both`）与 `default_plan`（`coding` / `payg`）控制可见 provider 与逻辑别名路由，同时保留 4 个显式隔离的 provider ID。
2. **Coding Plan 与按量付费（PAYG）完全隔离**：各自独立 KeyPool、上游路径与额度/余额查询，避免计费串用。
3. **双鉴权模式**：同时支持 **API Key** 与 **ZCode 浏览器 OAuth**（含 BigModel `403 CopyRefused` 时的 ZCode 4.0 短期 PAT 自动签发、缓存与 `401` 自动刷新重试，以及团队席位 `team` 登录）。
4. **严格保留客户端原生 `User-Agent`**：仅剥离客户端鉴权头与逐跳头，原样透传 `User-Agent`、`anthropic-beta`、`x-stainless-*` 等原生 Agent 请求头，客户端未带 `User-Agent` 时绝不私自注入。
5. **智谱 HTTP 200 拒绝信封解包**：对 `/v1/responses` 的非流式 JSON `200` 响应自动识别 `{"success":false,"code":...}` 拒绝信封并还原为真实 HTTP 状态码（`401` / `403` / `429` / `400` / `502`）回报 KeyPool；其余 `200` 与全部 SSE 流保持零拷贝 `BodyHandle` 直通。
6. **统一 `provider.quota` Schema**：直接复用自身推理 KeyPool 或 OAuth 凭据（无需额外管理 Key），支持 Coding Plan 滚动窗口与 PAYG 账户余额（国内 `CNY / ¥`、国际 `USD / $`）。

---

## Provider 清单与区域设置

| Provider ID | 区域 | 计费方式 | 鉴权方式 | 缺省 KeyPool |
| --- | --- | --- | --- | --- |
| `glm-bigmodel-coding` | 国内（CN · `open.bigmodel.cn`） | Coding Plan | `api_key`、`oauth` | `provider-glm/glm-bigmodel-coding` |
| `glm-bigmodel` | 国内（CN · `open.bigmodel.cn`） | Pay As You Go | `api_key` | `provider-glm/glm-bigmodel` |
| `glm-zai-coding` | 国际（Global · `api.z.ai`） | Coding Plan | `api_key`、`oauth` | `provider-glm/glm-zai-coding` |
| `glm-zai` | 国际（Global · `api.z.ai`） | Pay As You Go | `api_key` | `provider-glm/glm-zai` |

### 区域设置（`default` 模块设置）

```json
{
  "region": "cn",
  "default_plan": "coding"
}
```

- `region`：
  - `"both"`（默认）：暴露全部 4 个 provider；逻辑别名 `glm` / `glm-coding` / `glm-payg` 默认指向国内站。
  - `"cn"`（别名 `china` / `domestic` / `bigmodel` / `zhipu`）：仅暴露并允许国内两个 provider，别名均路由到 `open.bigmodel.cn`，并拒绝显式调用国际站点 `glm-zai*`。
  - `"global"`（别名 `intl` / `international` / `overseas` / `zai` / `z.ai`）：仅暴露并允许国际两个 provider，别名均路由到 `api.z.ai`，并拒绝显式调用国内站点 `glm-bigmodel*`。
- `default_plan`：`"coding"`（默认）或 `"payg"`，决定逻辑别名 `glm` 指向 Coding Plan 还是 PAYG。
- 声明式设置页（`ui-decl.describe`）提供 `zenpie-decl 1.1` `config_schema`、`StatusView` 与 `test_connection` 动作，并按当前 `region` 展示生效的 provider、上游地址、KeyPool 与官方控制台链接。

---

## 网关入口与上游映射

推理接口仅允许 `POST`；非 `POST` 或未声明路径在出站前直接返回 `invalid-input`。

| 网关路径 | `glm-bigmodel-coding` | `glm-bigmodel` | `glm-zai-coding` | `glm-zai` |
| --- | --- | --- | --- | --- |
| `/v1/chat/completions` | `https://open.bigmodel.cn/api/coding/paas/v4/chat/completions` | `https://open.bigmodel.cn/api/paas/v4/chat/completions` | `https://api.z.ai/api/coding/paas/v4/chat/completions` | `https://api.z.ai/api/paas/v4/chat/completions` |
| `/v1/responses` | `https://open.bigmodel.cn/api/v1/responses` | 不支持（返回 `invalid-input`） | `https://api.z.ai/api/v1/responses` | 不支持（返回 `invalid-input`） |
| `/v1/messages` | `https://open.bigmodel.cn/api/anthropic/v1/messages` | `https://open.bigmodel.cn/api/anthropic/v1/messages` | `https://api.z.ai/api/anthropic/v1/messages` | `https://api.z.ai/api/anthropic/v1/messages` |
| `/v1/embeddings` | `https://open.bigmodel.cn/api/coding/paas/v4/embeddings` | `https://open.bigmodel.cn/api/paas/v4/embeddings` | `https://api.z.ai/api/coding/paas/v4/embeddings` | `https://api.z.ai/api/paas/v4/embeddings` |
| `/v1/rerank` | `https://open.bigmodel.cn/api/coding/paas/v4/rerank` | `https://open.bigmodel.cn/api/paas/v4/rerank` | `https://api.z.ai/api/coding/paas/v4/rerank` | `https://api.z.ai/api/paas/v4/rerank` |
| `/v1/systemone` | `https://open.bigmodel.cn/api/coding/paas/v4/systemone` | `https://open.bigmodel.cn/api/paas/v4/systemone` | `https://api.z.ai/api/coding/paas/v4/systemone` | `https://api.z.ai/api/paas/v4/systemone` |

> **Anthropic 协议头**：调用 `/v1/messages` 时会同时写入 `x-api-key: <key>` 与 `Authorization: Bearer <key>`；若客户端未提供 `anthropic-version`，自动补 `2023-06-01`。

---

## 鉴权配置

### 方式一：API Key（Coding Plan 与 PAYG 均支持）

1. 获取 API Key：
   - 国内 BigModel：`https://open.bigmodel.cn/usercenter/proj-mgmt/apikeys`
   - 国际 Z.ai：`https://z.ai/manage-apikey/apikey-list`
2. 将 Key 加入对应 KeyPool（如 `provider-glm/glm-bigmodel-coding` 或 `provider-glm/glm-zai-coding`）。

`router-core` 路由示例：

```json
{
  "routes": [
    {
      "name": "glm-cn",
      "match": { "model": "glm-*" },
      "target": { "plugin": "provider-glm", "provider": "glm-bigmodel-coding" }
    }
  ]
}
```

### 方式二：ZCode 浏览器 OAuth（仅 Coding Plan 支持，手动测试指南）

OAuth 流程完全对齐 `magpie-community/plugins/packages/zcode`，支持国内 BigModel、国内 Z.ai CN、国际 Z.ai 与团队席位：

| 目标 Provider | `method` 取值 | 登录页面 | 说明 |
| --- | --- | --- | --- |
| `glm-bigmodel-coding` | `""` 或 `"bigmodel"` | `bigmodel.cn` | 智谱国内个人账号（无个人套餐时自动探测团队席位） |
| `glm-bigmodel-coding` | `"zai_cn"` | `zchat.z.ai` | 国内 Z.ai CN 账号 |
| `glm-bigmodel-coding` | `"team"` / `"zai_cn_team"` | `bigmodel.cn` / `zchat.z.ai` | 显式选择团队席位（`projectType == 2`） |
| `glm-zai-coding` | `""` 或 `"zai"` | `chat.z.ai` | 国际 Z.ai 个人账号（自动回退团队席位） |
| `glm-zai-coding` | `"team"` | `chat.z.ai` | 国际 Z.ai 团队席位 |

**手动测试步骤**：

1. **发起授权**：向宿主的 provider `authorize` 接口传入 `{"provider-id": "glm-bigmodel-coding", "method": "bigmodel"}`（国际站传 `"glm-zai-coding"` 与 `"zai"`）。
2. **浏览器登录**：打开返回 JSON 中的 `verification_uri`（已自动重写回跳至 `https://zcode.z.ai/app/oauth/login`），在浏览器完成登录确认。
3. **轮询完成**：按返回的 `interval`（默认 2 秒）调用 `finish`，传入 `{"provider-id": "...", "auth-id": "<authorize 返回的 auth_id>"}`：
   - 登录未完成时返回 `ErrorCode::Refused`（`"authorization_pending"`），宿主继续轮询；
   - 取消返回 `needs-reauth`，过期返回 `auth-expired`，并自动清理插件存储中的临时流程；
   - 成功后返回可存入 KeyPool 的持久化凭据 JSON：
     - 普通模式（`auth_type: "oauth"`）：包含项目 API Key（`id.secret`），直接用于推理和配额查询；
     - **BigModel `403 CopyRefused` 降级模式（`auth_type: "oauth_pat"`）**：当 `GET .../api_keys/copy/{id}` 被 BigModel 拒绝返回 `403` 时，自动切换为 ZCode 4.0 项目短期令牌模式——返回的凭据 JSON **不含短期 PAT 明文**，推理/模型/配额调用按需调用 `POST .../api_keys/{id}/access_tokens` 签发并缓存至插件隔离存储；遇到 `401` 或智谱 `code: 1000` 时自动重签并重试一次；也可显式调用 `provider.refresh` 强制换新。
4. **写入 KeyPool 验证**：把 `finish` 返回的 JSON 字符串存入对应 KeyPool，即可直接调用 `models`、`quota` 与 `/v1/chat/completions`、`/v1/responses`、`/v1/messages`。

> 跨站点隔离：将国内 OAuth 凭据放入国际 KeyPool（或反之）会在出站前被直接拒绝并标记失效，防止凭据误发到错误站点。

---

## 模型目录与配额 / 余额

### `provider.models`

- 请求 `{openai_base}/models`，与内置 GLM 能力表（`glm-5.4`、`glm-5.3`、`glm-5.3-flash`、`glm-5.2`、`glm-5-turbo`、`glm-4.7`、`glm-4.6`、`glm-4.5`、`glm-4.5-air`）合并并保留上游新增模型；支持 `openai_responses` 协议的模型显式声明 `web_search: {"protocols": ["openai_responses"], "with_function_tools": true, "quirks": []}`，其余显式声明空能力；
- 上游返回 `404` / `405` 时回退到内置精选清单（Key 保持健康）。

### `provider.quota`

与 ZenPie 统一配额 Schema 完全兼容：

- **Coding Plan**（`glm-bigmodel-coding` / `glm-zai-coding`）：
  - 调用 `GET {api_origin}/api/monitor/usage/quota/limit` 与 `GET {api_origin}/api/biz/subscription/list`（注意：这两个接口使用裸 `Authorization: <key>`，不加 `Bearer` 前缀）；
  - 返回 `plan`、`label`、`tier`、`unit: "Credits"`、`healthy`（主额度窗口耗尽时为 `false` 并附带 `warning`）、`expires_at`（北京时间 UTC+8 自动转为 RFC 3339 UTC）、`windows`（如 `5 小时`、`7 天`、`MCP · 本月`）。
- **Pay As You Go**（`glm-bigmodel` / `glm-zai`）：
  - 调用 `GET {api_origin}/api/biz/account/query-customer-account-report`（`Authorization: Bearer <key>`）；
  - 返回 `plan`、`label`、`currency`（`CNY` / `USD`）、`balance`（`availableBalance`）、`display`（`¥12.50` / `$12.50`）、`healthy`、`warning`（欠费时提示充值）、`windows: []`。
- **未配置凭据**：对应 KeyPool 为空时返回 `invalid-input` 与明确配置提示，供网关渲染为 `unconfigured`。

---

## KeyPool 健康回报规则

| 上游结果 | KeyPool 回报 | 冷却策略 |
| --- | --- | --- |
| `2xx`（非拒绝信封） / `400` / `404` / `422` | `ok` | 保持健康（客户端参数错不惩罚 Key） |
| `401` / `403` 或智谱 `code: 1000..=1005` / `1220` | `unauthorized` | 标为 `Invalid` |
| `402` 或智谱 `code: 1113`（余额/资源包不足） | `quota-exhausted` | 遵循 `Retry-After` 冷却（无头时走宿主退避）并自动切换下把 Key |
| `429` 或智谱 `code: 1302..=1399`（瞬时限流） | `rate-limited` | 仅记录限流指标并交由网关检查响应体或重试，不拉黑 Key |
| `5xx` 或传输超时 / 连接失败 | `transient-error` | 允许重试，不拉黑 Key |

---

## 权限声明与安全说明（`plugin.toml`）

- `http_allow_hosts = ["open.bigmodel.cn", "bigmodel.cn", "api.z.ai", "zcode.z.ai"]`
  - `open.bigmodel.cn` / `api.z.ai`：国内/国际推理、模型目录、配额监控与 PAYG 账户余额；
  - `bigmodel.cn` / `api.z.ai`：OAuth 客户信息、项目 API Key 签发与 PAT 刷新；
  - `zcode.z.ai`：ZCode CLI OAuth `init` 与 `poll`。
- `storage = true`：仅用于在插件隔离目录保存进行中的 OAuth 流程状态（完成/失败/过期后立即删除）、确定性熵池与短期 PAT 缓存；绝不访问宿主文件系统或环境变量。

---

## 构建与测试

```powershell
cargo fmt -p provider-glm -- --check
cargo clippy -p provider-glm --all-targets -- -D warnings
cargo clippy -p provider-glm --target wasm32-unknown-unknown -- -D warnings
cargo test -p provider-glm
```
