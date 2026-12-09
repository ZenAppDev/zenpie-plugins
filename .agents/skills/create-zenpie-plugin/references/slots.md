# 各槽位导出接口

权威定义：主仓 `wit/zenpie-plugin.wit`。handler 的 `args` 是以 WIT 参数名（kebab-case）为键的 JSON 对象。
每个插件都要额外导出 `ui-decl` 三件套（入参都含 `module`）：

```rust
zenpie_plugin::export!("ui-decl", "describe", ui_describe);
zenpie_plugin::export!("ui-decl", "render-view", ui_describe);   // 无多视图时复用 describe
zenpie_plugin::export!("ui-decl", "invoke-action", unsupported); // 无界面动作时返回 unsupported
```

## 宿主能力（`zenpie_plugin::guest::host`，仅 wasm32）

| 函数 | 说明 | 前置条件 |
| --- | --- | --- |
| `log(level, msg)` / `emit(module, &event)` / `sleep_ms(ms)` | 诊断、事件、受控休眠 | — |
| `settings(module, scope)` | 读用户设置（JSON） | — |
| `http_send(&req)` → `{status, headers, body}` | req: `{method, url, headers, body, "timeout-ms"}` | 主机在 `http_allow_hosts` 或用户已授权 |
| `body_from_bytes` / `body_read_chunk` / `body_read_all` / `body_new_pipe` / `body_write_chunk` / `body_finish` / `body_drop` | body 句柄（只在当次调用内有效） | — |
| `keypool_acquire(pool)` → `(key_id, secret)` / `keypool_report(pool, key_id, outcome, retry_ms)` | 宿主多 Key 调度；outcome 用 `kit::key_outcome(status, ..)` 计算 | — |
| `bus_invoke(slot, method, &payload)` | 跨插件调用（插件之间不直接互调） | 槽位在 `use_slots` 中 |
| `storage_read` / `storage_write` / `storage_delete` | 插件隔离 KV | `storage = true` |
| `path_exists` / `read_text_file` / `list_dir` / `probe_binary` | 只读本地探测（无写能力） | 仅 agent / skills；受 `agent_paths` / `probe_binaries` 约束 |

kit 封装（`zenpie_plugins_kit::wasm`）：`http`、`http_json`、`settings(module)`、`load_json(key)`、`save_json(key, &v)`。

## provider（world `provider-plugin`）

| 导出 | args 键 | 返回 |
| --- | --- | --- |
| `list-providers` | — | `[{"id","kind","protocols":["openai"|"anthropic"],"auth":["api_key"] 或 ["device_code"]}]` |
| `authorize` | `provider-id`, `method` | 开始授权（如设备码流程返回 `{auth_id, user_code, verification_uri, interval}`）；纯 API Key 插件返回 unsupported |
| `finish` | `provider-id`, `auth-id`, `input` | 完成授权；用户尚未确认时返回 `refused` 让宿主继续轮询 |
| `refresh` | `provider-id`, `cred` | 刷新凭据 |
| `models` | `provider-id`, `cred` | 模型列表 |
| `call` | `provider-id`, `cred`, `req`（http-request） | http-response；**请求/响应 body 句柄原样直通**（支持 SSE 流） |
| `quota` | `provider-id`, `cred` | 额度信息 |

要点：`cred.pool` 为空时用 provider-id 作为 KeyPool 名；先用 `kit::without_headers` 清掉客户端的 `authorization` / `x-api-key` / `host`
再加上游鉴权头（网关 Key 绝不能透传上游）；每次请求后都要 `keypool_report`。参考 `providers/std`（API Key）与 `providers/copilot`（OAuth 设备码 + 存储 token）。

## router（world `router-plugin`，exclusive）

| 导出 | args 键 | 返回 |
| --- | --- | --- |
| `select-candidates` | `route-ctx`（`{"op":"route","model","protocol"}` 或 `{"op":"list-models"}`） | 有序候选数组 / 模型列表 |
| `on-outcome` | `outcome`（`{plugin, provider, model, ok}`） | 无返回值 → handler 返回 `None` |

## mcp（world `mcp-hub-plugin`，exclusive）

`discover-catalog(ctx)`、`load-tool-schema(ctx, tool-id)`、`call-tool(ctx, tool-id, args)`。按目标 Agent 与 static/dynamic 模式返回目录视图。默认实现已内置于 `zenpied`，外部独占插件可按此接口覆写。

## skills（world `skills-hub-plugin`，exclusive，运行在 zenpie-agent）

`list-index(scope)` → L1 轻索引；`load-skill(skill-id)` → L2 正文；`load-asset(skill-id, rel-path)` → L3 资产（`list<u8>`，Base64）。默认实现已内置于 `zenpie-agent`，外部独占插件可按此接口覆写。

## agent（world `agent-plugin`，运行在 zenpie-agent，Plan-Only）

`list-agents`、`detect(agent-id)`、`plan-sync(agent-id, input)`、`plan-unsync(agent-id, input)`。
**直接用 kit**，不手写导出：

```rust
use zenpie_plugins_kit::agent::{Entry, Gateway, Profile, Scope, Structured, entry};
pub static PROFILE: Profile = Profile { plugin_id: "agent-xxx", agent_id: "xxx", label: "Xxx", binary: "xxx", global: Scope { .. }, workspace: Some(Scope { .. }) };
zenpie_plugins_kit::agent_plugin!(PROFILE);
```

- 插件只产出 `SyncPlan`（`EditStructured` / `EditManagedMarkdown` / `SyncSkill` / `ManageOwnedFile`），从不写盘；落盘由宿主复核白名单后执行。
- `Structured.format` 取 `"toml"` 或 `"jsonc"`；`owned` 列出解绑时整体删除的键（只删 ZenPie 自己的条目）。
- `plugin_id` 必须与 `plugin.toml` 的 `id` 一致；`agent_paths` 必须覆盖 Profile 中所有路径（自检单测会验证）。
- 清单通常 `http_allow_hosts = []`、`storage = false`，`probe_binaries = ["<binary>"]`。参考 `agents/dsh`、`agents/claude`。

## middleware（world `middleware-plugin`）

| 导出 | args 键 | 返回 |
| --- | --- | --- |
| `on-request` | `ctx`, `req` | `{"req": <改写后的请求或 null>, "short-circuit": <直接响应或 null>, "meta": <JSON 或 null>}` |
| `on-response` | `ctx`, `resp` | http-response（可改写；body 可用 pipe 流式改写） |

## observer（world `observer-plugin`）

`on-event(event-type, payload)` → `{"ok": null}`（即 `result(Ok(Value::Null))`）；`flush()` 同上。只读账本/指标，不应改变请求。
