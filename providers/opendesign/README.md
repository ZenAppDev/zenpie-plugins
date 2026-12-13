# Open Design (`provider-opendesign`)

Open Design Cloud（`open-design.ai` / Design Plan）模型供应商插件（`slot = "provider"`，`cardinality = "multi"`，`activation = "lazy"`），在 `zenpie` 中运行（插件 ABI 1.0）。

插件导出 `opendesign` 供应商，同时支持 **OAuth 设备码登录** 与 **API Key** 两种鉴权方式，两者共用同名 KeyPool（缺省 `provider-opendesign/opendesign`），可在同一池内混用或按需分池：

| 登录方式 | KeyPool 中存放的凭据 | 支持能力 |
| --- | --- | --- |
| **OAuth 设备码**（`authorize` → `finish`） | 控制面 + 模型面双 Key JSON（`runtime_key` `sk-amr-…` + `control_key` `vela_ctrl_…`） | 推理、`models`、`quota`（5 小时 / 7 天窗口、钱包余额、可用重置卡数）、`refresh` 状态核验 |
| **API Key** | 裸 `sk-amr-…` 字符串 | 推理、`models`（控制面 `amr-api` 不接受 API Key，无法查 Design Plan 额度） |

> 控制面 Key（`vela_ctrl_…`）只用于 `amr-api.open-design.ai`；若误将裸 `vela_ctrl_…` 放入池中用于推理或模型列表，插件会在发请求前拒绝并标记失效，绝不向模型面泄露控制面凭据。设备授权 `deviceSecret` 仅在 `authorize` → `finish` 期间暂存于插件隔离存储，批准或失效后立即删除；上游错误信息返回前一律经 `scrub()` 脱敏 `vela_ctrl_…` / `sk-amr-…` 片段。

## Capabilities

`provider-opendesign` 实现 `provider` WIT 接口的全部导出：

| 导出 | 行为 |
| --- | --- |
| `list-providers` | 导出 `opendesign`，协议 `openai` + `openai_responses` + `anthropic`，鉴权 `device_code` + `api_key`，`quota_supported: true` |
| `authorize` | 调用 `POST https://amr-api.open-design.ai/api/v1/cli/device-authorizations` 发起设备码登录；将 `deviceSecret` 存入插件隔离存储，返回 `{auth_id, user_code, verification_uri, interval, expires_at?, instructions}` |
| `finish` | 调用 `POST https://amr-api.open-design.ai/api/v1/cli/device-authorizations/{id}/token` 轮询审批状态；未批准返回 `refused`（`authorization_pending`），批准后清理临时存储并返回双 Key JSON 给宿主以 `enc:v1:` 加密入池，过期/被拒/401/404 时清理存储并返回 `needs-reauth` |
| `refresh` | Open Design 密钥为长期有效且不轮换；对 OAuth 凭据会请求 `GET /api/v1/workspaces/current` 核验登录是否仍有效（失效返回 `needs-reauth`）；对纯 API Key 返回 `unsupported` 且不惩罚池内 Key |
| `call` | 网关同协议转发到 `https://amr-link.open-design.ai/v1`（对话/透传及生图/视频创建为 `POST`，视频轮询与下载为 `GET`）。请求体零拷贝直通；响应体除 2xx `/v1/messages` SSE 流外亦零拷贝直通（含 `/v1/videos/{id}/content` 视频流直通），`/v1/messages` SSE 经增量管道修复 `amr-link` 伪 `redacted_thinking` 开块问题（真正的 Anthropic 加密 `redacted_thinking` 逐字节原样透传） |
| `models` | 拉取 `GET https://amr-link.open-design.ai/v1/models`（带 `runtime_key`），合并内置种子元数据（展示名、思考档位、模态并集）、Design Plan 扣除倍率与实测输出上限（`glm-5.3-flash` 钳制 `131072`、`gemini-3.8-flash` 钳制 `65536`），解禁生图/视频模型（`seedream*`/`gpt-image*`/`imagen*`/`veo*`/`sora*`/`seedance*`/`wan*`）并标注 `images`/`videos` 纯媒体协议与显式 `web_search` 空能力；支持可选白名单 `{"models": [...]}` |
| `quota` | 使用 OAuth 凭据的 `control_key` 依次读取 `workspaces/current`、`billing/preflight`、`billing/summary`（可选降级）与 `reset-cards?limit=100&tab=available`（可选降级），按 ZenPie 统一配额 Schema 输出 `{plan, label, tier, unit, account_status, healthy, warning?, expires_at?, currency, balance, display, windows: [{name, used, limit, usage_percent, resets_at, remaining_resets?}]}`；API Key 或未配置时返回清晰提示且不惩罚推理 Key |
| `ui-decl` | `form_settings` 声明式设置页（含 `zenpie-decl 1.1` `config_schema`、`StatusView` 与 `test_connection` 动作），说明两种登录方式、KeyPool 与上下游端点 |

## Configuration 与手动验证步骤

### 方式一：OAuth 设备码登录（推荐，支持完整 Design Plan 额度查询）

1. 在管理面发起设备码登录（可通过桌面端「模型供应商」或管理面 HTTP API）：

```bash
curl -X POST http://127.0.0.1:3626/api/v1/providers/provider-opendesign/opendesign/authorize \
  -H "X-Zenpie-Admin-Key: <ADMIN_KEY>" \
  -H "Content-Type: application/json" \
  -d '{"method":"device_code"}'
```

2. 响应返回 `auth_id`、`user_code` 与 `verification_uri`（形如 `https://open-design.ai/cloud/cli/activate?…`）。在浏览器打开 `verification_uri` 并核对 `user_code` 确认批准 CLI 登录。
3. 轮询完成登录（未批准前会返回 `refused` / `authorization_pending`，批准后宿主自动将双 Key 加密存入 KeyPool `provider-opendesign/opendesign`）：

```bash
curl -X POST http://127.0.0.1:3626/api/v1/providers/provider-opendesign/opendesign/finish \
  -H "X-Zenpie-Admin-Key: <ADMIN_KEY>" \
  -H "Content-Type: application/json" \
  -d '{"auth_id":"<AUTH_ID>","label":"my-opendesign"}'
```

### 方式二：API Key

直接将 `sk-amr-…` 加入 KeyPool `provider-opendesign/opendesign`：

```bash
curl -X POST http://127.0.0.1:3626/api/v1/keypools/provider-opendesign/opendesign/keys \
  -H "X-Zenpie-Admin-Key: <ADMIN_KEY>" \
  -H "Content-Type: application/json" \
  -d '{"label":"opendesign-key","secret":"sk-amr-...","weight":1,"priority":0}'
```

### 可选插件设置（模块 `default`）

```json
{
  "device_host": "my-workstation",
  "models": ["deepseek-v4.1-flash", "glm-5.3-flash", "claude-haiku-5.5"]
}
```

- `device_host`：设备码授权时展示在 Open Design 控制台的设备名（默认 `zenpie`）。
- `models`：可选对话模型白名单；不配置时返回账号实时可用的全部对话模型。
- `control_base` / `api_base`：高级覆盖项（仅当指向自定义网关并已在宿主 `granted-hosts` 授权对应主机时生效）。

### `router-core` 路由示例

```json
{
  "routes": [
    {
      "name": "opendesign-ds",
      "strategy": "failover",
      "candidates": [
        {"plugin": "provider-opendesign", "provider": "opendesign", "model": "deepseek-v4.1-flash", "protocol": "openai"},
        {"plugin": "provider-opendesign", "provider": "opendesign", "model": "deepseek-v4.1-flash", "protocol": "anthropic"}
      ]
    }
  ]
}
```

## 构建与测试

```bash
cargo test -p provider-opendesign      # 原生单测 + 真实 plugin.wasm 的 wasmi 端到端测试
cargo xtask build                      # 编译 Core Wasm → providers/opendesign/plugin.wasm
cargo xtask check                      # Stage 0 清单 + Stage 4 wasmi 校验 + 图标守门
```
