# 各槽位导出接口

权威定义在主仓 `wit/zenpie-plugin.wit`。handler 的 `args` 是一个 JSON 对象，键是 WIT 的参数名（kebab-case）。

## `ui-decl` 三件套

声明了 `[ui]` 或 `decl_version` 的插件要额外导出 `ui-decl` 的 `describe`、`render-view`、`invoke-action`（入参都含 `module`）。Stage 4 按这个条件判断是否缺导出，见主仓 `crates/zenpie-host/src/wasm/validate.rs` 的 `validate_module`。本仓库插件都写了 `decl_version`，所以都导。ABI `1.1` 插件改用 `export_1_1!`：

```rust
zenpie_plugin::export!("ui-decl", "describe", ui_describe);
zenpie_plugin::export!("ui-decl", "render-view", ui_describe);   // 无多视图时复用 describe
zenpie_plugin::export!("ui-decl", "invoke-action", invoke_action);
```

`describe` 返回 `PluginUiDescribe`（主仓 `crates/zenpie-decl/src/schema.rs`）：`1.0` 的 `layout` + `nodes`，以及 `1.1` 追加的 `config_schema`、`actions`、`status`。节点数上限 300、深度上限 6（`node.rs` 的 `MAX_NODES` / `MAX_DEPTH`），动作数与字段数上限在 `schema.rs` 的 `MAX_ACTIONS` / `MAX_CONFIG_FIELDS`。构造这些类型时写 `..Default::default()`，这样 `1.x` 追加字段不会让你的代码编译失败。

配置项里的 `FieldKind::Secret { pool }` 由宿主 KeyPool 加密存放；`FieldKind::AllowHosts` 交给宿主原生的 `granted-hosts` 管理，用户在这里授权的主机不必写进 `http_allow_hosts`（运行时宿主把两份来源合并后判定）。

## 宿主能力函数清单

宿主能力的函数清单在主仓 `crates/zenpie-plugin/src/guest.rs` 的 `host` 模块（ABI `1.1` 用 `v1_1::host`）。能力开关和 `[capabilities]` 键的对应关系在 [manifest.md](manifest.md) 中。

kit 里基于 ABI `1.0` 的 `guest::host` 做了封装，按模块分：

| 模块 | 用途 |
| --- | --- |
| `zenpie_plugins_kit::wasm` | `http`、`http_json`、`settings(module)`、`load_json`/`save_json`、`acquire_key`、`bearer_json_headers`、`report_send_failure`、`json_response`、`read_body_bounded`、`forward_inference_call` |
| `zenpie_plugins_kit::provider` | `ProviderDescriptor` builder、`AuthMethodSpec`、`auth_headers_for_path`、`bearer_auth_headers`、`anthropic_auth_headers`、`gemini_native_auth_headers`、`normalize_http_base_url`、`key_outcome_with_default_retry` |
| `zenpie_plugins_kit::quota` | `QuotaWindow`、`QuotaReply::{ok, unconfigured, unsupported, error}` |
| `zenpie_plugins_kit::net` | 出站请求构造与 URL 处理 |
| `zenpie_plugins_kit::catalog` | models.dev 目录、展示名与思考强度归一化 |
| `zenpie_plugins_kit::media` | 生图 / 生视频 |
| `zenpie_plugins_kit::agent` / `agent_skills` | `Profile`、`SyncPlan`、`agent_plugin!` 与技能同步 |
| `zenpie_plugins_kit`（根） | `header`、`header_value`、`without_headers`、`STRIPPED_HEADERS`、`str_of`、`action_call`、`join_url`、`retry_after_ms`、`key_outcome`、`b64_encode`/`b64_decode`、Base64URL、时间戳解析、`mcp_text_result`/`mcp_error_result` |

ABI `1.1` 插件直接调 `zenpie_plugin::guest::v1_1::host`，不要绕 kit 的 `1.0` 封装。

## provider（world `provider-plugin`）

| 导出 | args 键 | 返回 |
| --- | --- | --- |
| `list-providers` | — | 描述符数组，字段见下表 |
| `authorize` | `provider-id`, `method` | 开始授权（设备码返回 `{auth_id, user_code, verification_uri, interval}`；可附加 `local_import` / `host_pkce` / `callback_paths`）；纯 API Key 插件返回 unsupported |
| `finish` | `provider-id`, `auth-id`, `input` | 完成授权；用户尚未确认时返回 `refused` 让宿主继续轮询 |
| `refresh` | `provider-id`, `cred` | 刷新凭据 |
| `models` | `provider-id`, `cred` | 模型列表 |
| `call` | `provider-id`, `cred`, `req`（http-request） | http-response；请求和响应的 body 句柄原样传给上游，不要改动内容，这样 SSE 流式响应才能直通 |
| `quota` | `provider-id`, `cred` | 额度信息 |

`cred` 的线上形态是 `{"pool": <池名>}`，宿主的推理、模型、额度、授权路径都是这样传的；池名为空时用 provider-id 作 KeyPool 名。

**不要手写导出**：provider 槽位用 `zenpie_plugins_kit::export_provider_plugin!` 一次生成全部 7 个导出加 `ui-decl` 三件套（35 个现役 provider 都这么写）。宏有四个 arm，按鉴权形态选：

| 形态 | 必填键 | 其余导出 |
| --- | --- | --- |
| 纯 API Key、无 quota | `list_providers`、`models`、`call`、`ui_describe`、`ui_invoke_action`、`api_key_only_msg`、`quota_unsupported_msg` | `authorize`/`finish`/`refresh`/`quota` 返回 unsupported |
| 纯 API Key、有 quota | 同上，把 `quota_unsupported_msg` 换成 `quota` | `authorize`/`finish`/`refresh` 返回 unsupported |
| OAuth，含 refresh 与 quota | 再加 `authorize`、`finish`、`refresh`、`quota` | 无 |
| 设备码 OAuth，无 refresh/quota | `authorize`、`finish`、`models`、`call`、两个 ui 项、`unsupported_msg` | `refresh`/`quota` 返回 unsupported |

宏同时生成 wasm32 与原生桩两侧，所以 `models`/`call` 只传 wasm 函数路径即可。用法见 `providers/deepseek`（第二 arm）与 `providers/ollama`（第一 arm）。

**描述符字段**：`list-providers` 至少要给 `id`、`name`、`kind`、`protocols`、`auth`、`quota_supported`，再加 `default_base_url`、`brand_label`、`auth_methods`——[test-support](../../../../test-support) 的 `assert_provider_stage4_contract!` 逐项断言这三个扩展字段非空，漏了测试就红。完整字段集（`short_label`、`aliases`、`region`、`plan`/`plan_label`、`key_prefixes`、`console_url`、`quota_pool`、`extra_pools`、`supports_custom_endpoints`）由 `zenpie_plugins_kit::provider::ProviderDescriptor` 的 builder 逐项生成，不要手拼 JSON。

**宿主注入时钟**：宿主对 `interface == "provider"` 的每次调用都往 args 里塞 `now-unix-secs`（主仓 `crates/zenpie-host/src/wasm.rs` 的 `inject_provider_now`），覆盖插件自己传的值。过期判断只读这个字段，并且要容忍旧宿主没有它。

**授权扩展**：`authorize` 结果可以带 `zenpie-decl` 的 `ProviderAuthorizeExtensions`——`local_import`（本机凭据导入源，路径受 `local_import_paths` 约束）、`host_pkce`（宿主用 CSPRNG 生成 `state`/`code_verifier`）、`callback_paths`（回环回调允许的路径）。Wasm 侧不能自己读本地文件，也不能自己造 PKCE 随机数。见主仓 ADR-0027。

要点：每次请求先用 `kit::without_headers(client_headers, kit::STRIPPED_HEADERS)` 清掉客户端凭据和逐跳 header，再加上游鉴权头。网关 Key 绝不能透传给上游。每次请求后都要 `keypool_report`（失败用 `kit::report_send_failure`，outcome 用 `kit::key_outcome` 计算）。参考 `providers/deepseek`（极简 API Key）、`providers/ollama`（私网免密）、`providers/copilot`（OAuth 设备码 + 存储 token）、`providers/kiro`（本机凭据导入 + 额度）。

## router（world `router-plugin`，exclusive）

| 导出 | args 键 | 返回 |
| --- | --- | --- |
| `select-candidates` | `route-ctx`（`{"op":"route","model","protocol"}` 或 `{"op":"list-models"}`） | 三态，见下 |
| `on-outcome` | `outcome`（`{plugin, provider, model, ok}`） | 无返回值 → handler 返回 `None` |

`op="list-models"` 返回模型列表数组。`op="route"` 的返回被宿主 `parse_router_reply`（主仓 `crates/zenpie-gateway/src/gateway/routing.rs`）按三态解析：旧式候选数组、`{"need_prompt_digest": true}`（插件请求宿主先构造脱敏摘要再重入，仅第一步允许，重入时 ctx 里带 `prompt_digest`）、以及 `{"candidates": [...], "decision": ...}`。参考 `core/router-core` 的 `decision.rs`。

## protocol（world `protocol-plugin`，exclusive，ABI `1.1`）

用 `abi_section_1_1!("protocol-plugin")`、`export_1_1!` 和 `zenpie_plugin::guest::v1_1::host`。清单里声明 `abi_version = "1.1"`。主仓不内置协议转换，也没有替代实现：插件缺失或未启用时，跨协议请求直接报错提示用户安装/启用（`crates/zenpie-gateway/src/gateway/protocol.rs`），不会悄悄退回旧实现。见主仓 ADR-0023。参考 `core/protocol-bridge`。

| 导出 | args 键 | 返回 |
| --- | --- | --- |
| `capabilities` | — | 支持的协议列表、转换对矩阵（`pairs`）与 `supports_strict` |
| `translate-request` | `ctx`, `req`（http-request） | `{"req": <转换后的请求>, "meta": <透传给响应转换的 JSON 或 null>, "warnings": [<string>]}` |
| `translate-response` | `ctx`, `resp`（http-response） | `{"resp": <转换后的响应>, "warnings": [<string>]}`；流式 SSE 经 `body_new_pipe` + `early_return` 增量改写后返回 `None` |

## mcp（world `mcp-hub-plugin`，exclusive）

`discover-catalog(ctx)`、`load-tool-schema(ctx, tool-id)`、`call-tool(ctx, tool-id, args)`。按目标 Agent 和 static/dynamic 模式返回目录视图。参考官方独立插件 `core/mcp-hub`。主仓不保留内置回退实现，插件不在时宿主不会退回旧实现，这点和 protocol 槽位一样，见 ADR-0023。

本槽位额外可用 `mcp_stdio_call(&req)`。宿主负责命令和 env 隔离、超时和进程树清理。清单里要声明 `mcp_stdio = true`，否则 Stage 4 就把这个导入判为 `AbiImportUnknown`。访问回环 HTTP MCP 端点还要声明 `allow_local_http = true`。两个键的校验在主仓 `crates/zenpie-host/src/manifest.rs` 的 `validate_capabilities` 中。

## skills（world `skills-hub-plugin`，exclusive，运行在 zenpie-agent）

`list-index(scope)` → L1 轻索引；`load-skill(skill-id)` → L2 正文；`load-asset(skill-id, rel-path)` → L3 资产（`list<u8>`，Base64）。参考官方独立插件 `core/skills-hub`，通过只读 `$ZENPIE_SKILLS/**` 按需懒读技能正文与资产，避免把正文内联进 `settings()` 撞上 16 MiB 的 ABI 上限（主仓 `crates/zenpie-agent/src/skills_library.rs`）。清单里 `agent_paths = ["$ZENPIE_SKILLS/**"]`。

## agent（world `agent-plugin`，运行在 zenpie-agent，Plan-Only）

`list-agents`、`detect(agent-id)`、`plan-sync(agent-id, input)`、`plan-unsync(agent-id, input)`。不要手写这四个导出，直接用 kit：

```rust
use zenpie_plugins_kit::agent::{Profile, Scope, Structured};
pub static PROFILE: Profile = Profile {
    plugin_id: "agent-xxx",          // 必须等于 plugin.toml 的 id
    agent_id: "xxx",
    label: "Xxx",
    global: Scope { structured: &[], rules: None, skills: None },
    workspace: None,
    ..Profile::DEFAULTS
};
zenpie_plugins_kit::agent_plugin!(PROFILE);
```

`Profile` 共 10 个字段（[`kit/src/agent.rs`](../../../../kit/src/agent.rs)）：`plugin_id`、`agent_id`、`label`、`short_label`、`aliases`、`binary`、`probe_paths`、`auth_delivery`、`global`、`workspace`。

- **不要手写全 10 个字段**：`aliases`、`short_label`、`probe_paths`、`auth_delivery` 多数插件用默认值，统一在末尾写 `..Profile::DEFAULTS`。19 个现役 agent 插件全部这么写。
- 脚手架生成的 agent 骨架只填了 8 个字段、且没有 `..Profile::DEFAULTS`，生成后要先补 `..Profile::DEFAULTS` 才能编过（`cargo xtask new agent agent-xxx` 之后立刻改）。
- `agent_plugin!` 会生成全部 7 个导出（agent 四个 + `ui-decl` 三件套）以及一个自检单测：读本 crate 编进来的 `plugin.toml`，断言 Profile 里所有计划写入路径都被 `agent_paths` 覆盖（`agent::self_check`）。
- `probe_paths` 是非 PATH 目录下的附加探测位置；`auth_delivery` 声明独立 API Key 交付，可带系统钥匙串条目（`KeychainSpec` 的 `account` / `trusted_apps`），同步模型时宿主据此生成 `keychain` 操作。参考 `agents/zed`。
- 插件只产出 `SyncPlan`，操作种类是 `edit_structured` / `edit_managed_markdown` / `sync_skill` / `manage_owned_file` / `keychain`，从不写盘。落盘由宿主复核白名单后执行。
- `Structured.format` 可以取 `"toml"`、`"jsonc"` 或 `"yaml"`（现役插件三种都在用）。`owned` 列出解绑时整体删除的键，只删 ZenPie 自己的条目。
- 清单通常 `http_allow_hosts = []`、`storage = false`，`probe_binaries = ["<binary>"]`，`agent_paths` 覆盖 Profile 里出现的每个前缀。参考 `agents/dsh`（最小）、`agents/kiro-crew`（多文件 + jsonc）。

## middleware（world `middleware-plugin`）

| 导出 | args 键 | 返回 |
| --- | --- | --- |
| `on-request` | `ctx`, `req` | `{"req": <改写后的请求或 null>, "short-circuit": <直接响应或 null>, "meta": <JSON 或 null>}` |
| `on-response` | `ctx`, `resp` | http-response（可改写；流式 SSE 或大响应建议经 `body_new_pipe` + `early_return` 边读边写后返回 `None`） |

参考 `middleware/redact`。

## observer（world `observer-plugin`）

`on-event(event-type, payload)` → `{"ok": null}`（即 `result(Ok(Value::Null))`）；`flush()` 同上。只读账本、指标和链路导出，不应改变请求。参考 `observers/budget`（本地账本 + Webhook）、`observers/otel`（OTLP 批量导出）、`observers/usage`（请求追踪与查询动作）。

## tools（world `tools-plugin`，multi）

| 导出 | args 键 | 返回 |
| --- | --- | --- |
| `discover-tools` | `ctx` | `{"tools": [...]}`；不登记到 /mcp 时返回 `{"tools": []}`，只用 `ui-decl` 提供后台能力 |
| `load-tool-schema` | `tool`, `ctx` | 单个工具的入参 Schema |
| `call-tool` | `tool`, `arguments`, `ctx` | 工具调用结果 |

`discover-tools` 的每项按主仓 `crates/zenpie-gateway/src/gateway/tools_reflect.rs` 的 `parse_reflected_tools` 解析：必填 `name`（空名整项丢弃），可选 `title`、`description`、`input_schema`（或 `inputSchema`）、`annotations`、`category`、`category_label`；顶层还可给 `plugin_description` 与 `category_label` 覆盖插件级展示文案。返回形式也可以是裸数组。

宿主会剥掉 `now_unix_secs` 后用它做元数据缓存键，所以别把时间戳塞进 `discover-tools` 的输出。

`tools` 是多例槽位（目录 `tools/<name>/`），工具既可以反射成 /mcp 工具给 AI 调用，也可以只通过 `ui-decl` 提供后台能力。脚手架（`cargo xtask new tools tools-<name>`）生成的骨架**已经导出这三个函数**（`discover-tools` 返回空列表，另两个返回 unsupported），按需替换实现即可。参考 `tools/web-search`（多源联网搜索）、`tools/media-gen`（经 `use_slots` 委托 `provider`）、`tools/git-sync`、`tools/model-catalog`。

## 错误码

`PluginError` 的 `code` 必须是 WIT `error-code` 的 case 名：`needs-reauth`、`quota-exhausted`、`refused`、`device-unavailable`、`state-mismatch`、`auth-expired`、`invalid-input`、`unauthorized`、`capability-denied`、`timeout`、`unsupported`、`internal`。宿主把它映射成自己的 `ErrorCode` 做下游处理（例如 `quota` 的 `unsupported` 会让供应商页显示「不支持查询」）。不认识的码按 `internal` 处理，并记一条告警，所以别自创码——例如写 `rate-limited` 会被降级成 `internal`。
