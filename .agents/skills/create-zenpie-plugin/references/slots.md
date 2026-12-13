# 各槽位导出接口

权威定义在主仓 `wit/zenpie-plugin.wit`。handler 的 `args` 是一个 JSON 对象，键是 WIT 的参数名（kebab-case）。声明了 `[ui]` 或 `decl_version` 的插件，要额外导出 `ui-decl` 三件套（入参都含 `module`；不是所有插件都必须导，清单里没声明 `[ui]` 也没写 `decl_version` 的不强制）。ABI `1.1` 插件改用 `export_1_1!`：

```rust
zenpie_plugin::export_1_1!("ui-decl", "describe", ui_describe);
zenpie_plugin::export_1_1!("ui-decl", "render-view", ui_describe);   // 无多视图时复用 describe
zenpie_plugin::export_1_1!("ui-decl", "invoke-action", unsupported); // 无界面动作时返回 unsupported
```

## 宿主能力函数清单

宿主能力的函数清单在主仓 `crates/zenpie-plugin/src/guest.rs` 的 `host` 模块（ABI `1.1` 用 `v1_1::host`）。能力开关和 `[capabilities]` 键的对应关系在 [manifest.md](manifest.md) 中。

kit 里基于 ABI `1.0` 的 `guest::host` 做了封装（`zenpie_plugins_kit::wasm`）：`http`、`http_json`、`settings(module)`、`load_json(key)`、`save_json(key, &v)`、`acquire_key`、`bearer_json_headers`、`report_send_failure`。ABI `1.1` 插件直接调 `zenpie_plugin::guest::v1_1::host`。

## provider（world `provider-plugin`）

| 导出 | args 键 | 返回 |
| --- | --- | --- |
| `list-providers` | — | `[{"id","kind","protocols":["openai"|"anthropic"|"gemini", ...],"auth":["api_key"] 或 ["device_code"] 或 ["none","api_key"]}]` |
| `authorize` | `provider-id`, `method` | 开始授权（如设备码流程返回 `{auth_id, user_code, verification_uri, interval}`）；纯 API Key 插件返回 unsupported |
| `finish` | `provider-id`, `auth-id`, `input` | 完成授权；用户尚未确认时返回 `refused` 让宿主继续轮询 |
| `refresh` | `provider-id`, `cred` | 刷新凭据 |
| `models` | `provider-id`, `cred` | 模型列表 |
| `call` | `provider-id`, `cred`, `req`（http-request） | http-response；请求和响应的 body 句柄原样传给上游，不要改动内容，这样 SSE 流式响应才能直通 |
| `quota` | `provider-id`, `cred` | 额度信息 |

要点：`cred.pool` 为空时用 provider-id 作为 KeyPool 名。每次请求先用 `kit::without_headers(client_headers, kit::STRIPPED_HEADERS)` 清掉客户端凭据和逐跳 header，再加上游鉴权头。网关 Key 绝不能透传给上游。每次请求后都要 `keypool_report`。参考 `providers/deepseek`（极简 API Key）、`providers/ollama`（私网免密）、`providers/copilot`（OAuth 设备码 + 存储 token）。

## router（world `router-plugin`，exclusive）

| 导出 | args 键 | 返回 |
| --- | --- | --- |
| `select-candidates` | `route-ctx`（`{"op":"route","model","protocol"}` 或 `{"op":"list-models"}`） | `op="route"` 统一返回 `{"candidates": [...], "decision": ...}`；`op="list-models"` 返回模型列表数组 |
| `on-outcome` | `outcome`（`{plugin, provider, model, ok}`） | 无返回值 → handler 返回 `None` |

## protocol（world `protocol-plugin`，exclusive，ABI `1.1`）

用 `abi_section_1_1!("protocol-plugin")`、`export_1_1!` 和 `zenpie_plugin::guest::v1_1::host`。清单里声明 `abi_version = "1.1"`。主仓已经不内置路由引擎和协议转换，也没有内置的替代实现。宿主只负责把请求交给这个插件；插件缺失时跨协议转换直接报错提醒用户装插件，不会悄悄退回旧实现。见主仓 ADR-0023（`docs/adr/0023-Pluginize-gateway-routing-and-protocol-codecs-wi.md`）。参考 `core/protocol-bridge`。

| 导出 | args 键 | 返回 |
| --- | --- | --- |
| `capabilities` | — | 支持的协议列表、转换对矩阵（`pairs`）与 `supports_strict` |
| `translate-request` | `ctx`, `req`（http-request） | `{"req": <转换后的请求>, "meta": <透传给响应转换的 JSON 或 null>, "warnings": [<string>]}` |
| `translate-response` | `ctx`, `resp`（http-response） | `{"resp": <转换后的响应>, "warnings": [<string>]}`；流式 SSE 经 `body_new_pipe` + `early_return` 增量改写后返回 `None` |

## mcp（world `mcp-hub-plugin`，exclusive）

`discover-catalog(ctx)`、`load-tool-schema(ctx, tool-id)`、`call-tool(ctx, tool-id, args)`。按目标 Agent 和 static/dynamic 模式返回目录视图。参考官方独立插件 `core/mcp-hub`。主仓不保留内置回退实现，插件不在时宿主不会退回旧实现，这点和 protocol 槽位一样，见 ADR-0023。

本槽位额外可用 `mcp_stdio_call(&req)`。宿主负责命令和 env 隔离、超时和进程树清理。清单里要声明 `mcp_stdio = true`。访问回环 HTTP MCP 端点还要声明 `allow_local_http = true`。两个键的校验在主仓 `crates/zenpie-host/src/manifest.rs` 的 `validate_capabilities` 中。

## skills（world `skills-hub-plugin`，exclusive，运行在 zenpie-agent）

`list-index(scope)` → L1 轻索引；`load-skill(skill-id)` → L2 正文；`load-asset(skill-id, rel-path)` → L3 资产（`list<u8>`，Base64）。参考官方独立插件 `core/skills-hub`，通过只读 `$ZENPIE_SKILLS/**` 按需读取技能正文与资产。

## agent（world `agent-plugin`，运行在 zenpie-agent，Plan-Only）

`list-agents`、`detect(agent-id)`、`plan-sync(agent-id, input)`、`plan-unsync(agent-id, input)`。不要手写这四个导出，直接用 kit：

```rust
use zenpie_plugins_kit::agent::{Entry, Gateway, Profile, Scope, Structured, entry};
pub static PROFILE: Profile = Profile {
    plugin_id: "agent-xxx",
    agent_id: "xxx",
    label: "Xxx",
    short_label: Some("Xxx"),
    aliases: &[],
    binary: "xxx",
    global: Scope { .. },
    workspace: Some(Scope { .. }),
};
zenpie_plugins_kit::agent_plugin!(PROFILE);
```

`Profile` 有 8 个字段：`plugin_id`、`agent_id`、`label`、`short_label`、`aliases`、`binary`、`global`、`workspace`。只想填核心字段时，可以在后面加 `..Profile::DEFAULTS`。[kit/src/agent.rs](../../../../kit/src/agent.rs) 定义了 `Profile` 和 `Profile::DEFAULTS`。脚手架生成的 agent 骨架把 8 个字段都写全了。

- 插件只产出 `SyncPlan`（`EditStructured` / `EditManagedMarkdown` / `SyncSkill` / `ManageOwnedFile`），从不写盘。落盘由宿主复核白名单后执行。
- `Structured.format` 可以取 `"toml"`、`"jsonc"` 或 `"yaml"`。`owned` 列出解绑时整体删除的键，只删 ZenPie 自己的条目。
- `plugin_id` 必须与 `plugin.toml` 的 `id` 一致。`agent_paths` 必须覆盖 Profile 中所有路径（自检单测会验证）。
- 清单通常 `http_allow_hosts = []`、`storage = false`，`probe_binaries = ["<binary>"]`。参考 `agents/dsh`、`agents/claude`。

## middleware（world `middleware-plugin`）

| 导出 | args 键 | 返回 |
| --- | --- | --- |
| `on-request` | `ctx`, `req` | `{"req": <改写后的请求或 null>, "short-circuit": <直接响应或 null>, "meta": <JSON 或 null>}` |
| `on-response` | `ctx`, `resp` | http-response（可改写；流式 SSE 或大响应建议经 `body_new_pipe` + `early_return` 边读边写后返回 `None`） |

参考 `middleware/redact`。

## observer（world `observer-plugin`）

`on-event(event-type, payload)` → `{"ok": null}`（即 `result(Ok(Value::Null))`）；`flush()` 同上。只读账本、指标和链路导出，不应改变请求。参考 `observers/budget` 与 `observers/otel`。

## tools（world `tools-plugin`，multi）

| 导出 | args 键 | 返回 |
| --- | --- | --- |
| `discover-tools` | `ctx` | `{"tools": [<工具描述>]}`；不把工具登记到 /mcp 时返回 `{"tools": []}`，只用 `ui-decl` 提供后台能力 |
| `load-tool-schema` | `tool`, `ctx` | 单个工具的入参 Schema |
| `call-tool` | `tool`, `arguments`, `ctx` | 工具调用结果 |

`tools` 是多例槽位（目录 `tools/<name>/`），工具既可以登记到 /mcp 给 AI 像 MCP 工具一样调用，也可以只通过 `ui-decl` 提供后台能力。脚手架（`cargo xtask new tools tools-<name>`）目前生成的骨架缺了上面这三个导出，需要照着 `tools/web-search` 手写补齐。参考 `tools/web-search`（多源联网搜索）、`tools/media-gen`（经 `use_slots` 委托 `provider`）、`tools/git-sync`、`tools/model-catalog`。
