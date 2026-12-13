# 各槽位导出接口

权威定义：主仓 `wit/zenpie-plugin.wit`（`package zenpie:plugin@1.1.0;`）。handler 的 `args` 是以 WIT 参数名（kebab-case）为键的 JSON 对象。
每个插件都要额外导出 `ui-decl` 三件套（入参都含 `module`；ABI `1.1` 插件改用 `export_1_1!`）：

```rust
zenpie_plugin::export!("ui-decl", "describe", ui_describe);
zenpie_plugin::export!("ui-decl", "render-view", ui_describe);   // 无多视图时复用 describe
zenpie_plugin::export!("ui-decl", "invoke-action", unsupported); // 无界面动作时返回 unsupported
```

## 宿主能力（`zenpie_plugin::guest::host` / `v1_1::host`，仅 wasm32）

| 函数 | 要点 |
| --- | --- |
| `log(level, msg)` / `emit(module, &event)` / `sleep_ms(ms)` | 诊断、事件、受控休眠 |
| `settings(module, scope)` | 读用户设置（JSON） |
| `http_send(&req)` → `{status, headers, body}` | req: `{method, url, headers, body, "timeout-ms"}`；主机须在 `http_allow_hosts` 或用户已授权 |
| body 句柄：`body_from_bytes` / `body_read_chunk` / `body_read_all` / `body_new_pipe` / `body_write_chunk` / `body_finish` / `body_drop` | 只在当次调用内有效 |
| `early_return(&value)` | 提前交出返回值（常配合 `body_new_pipe` 先返回响应头，再边读边写流式体）；**调用后 handler 必须返回 `None`** |
| `keypool_acquire(pool)` → `(key_id, secret)` / `keypool_report(pool, key_id, outcome, retry_ms)` | 宿主多 Key 调度；outcome 用 `kit::key_outcome(status, ..)` 计算 |
| `bus_invoke(slot, method, &payload)` | 跨插件调用（插件之间不直接互调）；槽位须在 `use_slots` 中 |
| `storage_read` / `storage_write` / `storage_delete` | 插件隔离 KV；须 `storage = true` |
| `path_exists` / `read_text_file` / `list_dir` / `probe_binary` | 只读本地探测（无写能力）；仅 agent / skills，受 `agent_paths` / `probe_binaries` 约束 |

kit 封装（`zenpie_plugins_kit::wasm`，基于 ABI `1.0` `guest::host`）：`http`、`http_json`、`settings(module)`、`load_json(key)`、`save_json(key, &v)`、`acquire_key`、`bearer_json_headers`、`report_send_failure`。ABI `1.1` 插件直接调用 `zenpie_plugin::guest::v1_1::host`。

## provider（world `provider-plugin`）

| 导出 | args 键 | 返回 |
| --- | --- | --- |
| `list-providers` | — | `[{"id","kind","protocols":["openai"|"anthropic"|"gemini", ...],"auth":["api_key"] 或 ["device_code"] 或 ["none","api_key"]}]` |
| `authorize` | `provider-id`, `method` | 开始授权（如设备码流程返回 `{auth_id, user_code, verification_uri, interval}`）；纯 API Key 插件返回 unsupported |
| `finish` | `provider-id`, `auth-id`, `input` | 完成授权；用户尚未确认时返回 `refused` 让宿主继续轮询 |
| `refresh` | `provider-id`, `cred` | 刷新凭据 |
| `models` | `provider-id`, `cred` | 模型列表 |
| `call` | `provider-id`, `cred`, `req`（http-request） | http-response；**请求/响应 body 句柄原样直通**（支持 SSE 流） |
| `quota` | `provider-id`, `cred` | 额度信息 |

要点：`cred.pool` 为空时用 provider-id 作为 KeyPool 名；先用 `kit::without_headers(client_headers, kit::STRIPPED_HEADERS)` 清掉客户端凭据与逐跳头，再加对应上游鉴权头（网关 Key 绝不能透传上游）；每次请求后都要 `keypool_report`。参考 `providers/deepseek`（极简 API Key）、`providers/ollama`（私网免密）与 `providers/copilot`（OAuth 设备码 + 存储 token）。

## router（world `router-plugin`，exclusive）

| 导出 | args 键 | 返回 |
| --- | --- | --- |
| `select-candidates` | `route-ctx`（`{"op":"route","model","protocol"}` 或 `{"op":"list-models"}`） | `op="route"` 统一返回 `{"candidates": [...], "decision": ...}`；`op="list-models"` 返回模型列表数组 |
| `on-outcome` | `outcome`（`{plugin, provider, model, ok}`） | 无返回值 → handler 返回 `None` |

## protocol（world `protocol-plugin`，exclusive，ABI `1.1`）

使用 `abi_section_1_1!("protocol-plugin")`、`export_1_1!` 与 `zenpie_plugin::guest::v1_1::host`，清单声明 `abi_version = "1.1"`、`min_host_version = "0.0.1"`。

| 导出 | args 键 | 返回 |
| --- | --- | --- |
| `capabilities` | — | 支持的协议列表、转换对矩阵（`pairs`）与 `supports_strict` |
| `translate-request` | `ctx`, `req`（http-request） | `{"req": <转换后的请求>, "meta": <透传给响应转换的 JSON 或 null>, "warnings": [<string>]}` |
| `translate-response` | `ctx`, `resp`（http-response） | `{"resp": <转换后的响应>, "warnings": [<string>]}`；流式 SSE 经 `body_new_pipe` + `early_return` 增量改写后返回 `None` |

默认四协议兜底转换已内置于 `zenpie`，外部独占插件按此接口覆写。参考 `core/protocol-bridge`。

## mcp（world `mcp-hub-plugin`，exclusive）

`discover-catalog(ctx)`、`load-tool-schema(ctx, tool-id)`、`call-tool(ctx, tool-id, args)`。按目标 Agent 与 static/dynamic 模式返回目录视图。参考官方独立插件 `core/mcp-hub`（宿主仅保留原语与旧版兼容回退）。

本槽位额外可用宿主 `mcp_stdio_call(&req)`（协议无关的 stdio JSON 行步骤交换，宿主负责命令/env 隔离、超时与进程树清理），须在清单声明 `mcp_stdio = true`；访问回环 HTTP MCP 端点还须 `allow_local_http = true`。

## skills（world `skills-hub-plugin`，exclusive，运行在 zenpie-agent）

`list-index(scope)` → L1 轻索引；`load-skill(skill-id)` → L2 正文；`load-asset(skill-id, rel-path)` → L3 资产（`list<u8>`，Base64）。参考官方独立插件 `core/skills-hub`，通过只读 `$ZENPIE_SKILLS/**` 按需读取技能正文与资产。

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
| `on-response` | `ctx`, `resp` | http-response（可改写；流式 SSE 或大响应建议经 `body_new_pipe` + `early_return` 边读边写后返回 `None`） |

参考 `middleware/redact`。

## observer（world `observer-plugin`）

`on-event(event-type, payload)` → `{"ok": null}`（即 `result(Ok(Value::Null))`）；`flush()` 同上。只读账本/指标/链路导出，不应改变请求。参考 `observers/budget` 与 `observers/otel`。

## tools（world `tools-plugin`，multi）

| 导出 | args 键 | 返回 |
| --- | --- | --- |
| `discover-tools` | `ctx` | `{"tools": [<工具描述>]}`；不反射为 MCP 工具时返回 `{"tools": []}`，只用 `ui-decl` 提供后台能力 |
| `load-tool-schema` | `tool`, `ctx` | 单个工具的入参 Schema |
| `call-tool` | `tool`, `arguments`, `ctx` | 工具调用结果 |

`tools` 已是落地的最小权限多例槽位（`tools/<name>/`，`cargo xtask new tools <name>` 可生成骨架），既可反射为标准 `/mcp` 工具，也可纯 `ui-decl` 提供能力。参考 `tools/web-search`（多源联网搜索）、`tools/media-gen`（经 `use_slots` 委托 `provider`）、`tools/git-sync`、`tools/model-catalog`。
