//! `mcp-hub`：唯一 MCP 总控（`mcp` 独占槽位），同时承载反射为 MCP 工具的联网搜索
//! `web_search` / `fetch`（07-websearch.md，见 [`search`]）。
//!
//! 设置（模块 `default`）：
//!
//! ```json
//! {
//!   "servers": [
//!     {
//!       "id": "context7",
//!       "label": "Context7",
//!       "url": "https://mcp.context7.com/mcp",
//!       "auth_pool": null,
//!       "auth_headers": [{"name": "context7_api_key", "pool": "mcp-context7-0", "bearer": false}]
//!     }
//!   ],
//!   "search": {"sources": [{"id": "anysearch", "kind": "anysearch"}, {"id": "tavily", "kind": "tavily"}]},
//!   "assignments": [
//!     {"id": "context7", "targets": {"mode": "specific", "agents": ["claude"]}, "load_mode": "dynamic"},
//!     {"id": "web_search", "targets": {"mode": "specific", "agents": ["claude"]}, "load_mode": "dynamic"}
//!   ]
//! }
//! ```
//!
//! - 上游：MCP Streamable HTTP（JSON 或 SSE 响应），每次操作先 `initialize` 取会话；
//!   stdio 上游需要宿主子进程能力（ABI 变更），本版本不支持；
//! - `discover-catalog({ctx: {agent, include_dynamic}})`：按 `assignments` 过滤可见服务；`static` 服务拉取完整工具，
//!   `dynamic` 服务在 `include_dynamic` 为假时只返回占位条目（不连接上游，命中才展开）；
//! - 工具命名 `<server>__<tool>`，id 为 `<server>::<tool>`；`call-tool` 再次校验可见性（纵深防御）。
//! - 内置搜索工具 id / 名称即 `web_search` / `fetch`，分配记录与上游服务同列存放在 `assignments`，
//!   但**没有分配记录时默认不可见**；上游服务 id 不得与之重名。
//! - 自定义服务的主机需要用户在宿主界面授权（`granted-hosts`）。
//! - **对等节点工具（08-multi-instance-federation.md §5.1）**：宿主在 `discover-catalog` 的 `ctx.peers` 里下发各在线、
//!   且调用方 API Key 安全域允许的对等节点导出的**自有** MCP 工具；本插件按分配记录 `peer:<peer_id>`
//!   （整节点一行，与上游服务同粒度）决定加载什么 · 给哪个 Agent · 静态还是动态，**没有分配记录时默认不可见**（§7.3：
//!   新增对等节点不会自动扩大任何 Agent 的可见范围）。条目带 `peer: {id, tool}`，调用由宿主单跳转发，插件不直连对端。
//!   命名：默认保留对端原生工具名；与内置搜索工具、本机上游服务前缀 `<server>__` 或其他节点同名工具冲突时改为
//!   `<peer_id>__<tool>`，同一 Agent 的 `tools/list` 与 `tools/call` 始终得到同一名字。

use serde_json::{Value, json};
use zenpie_decl::{Assignment, LoadMode, Targets, assignments_of};
use zenpie_plugins_kit::str_of;

pub mod net;
pub mod registry;
pub mod search;

/// 上游 MCP 服务的一条鉴权请求头声明（引用的 KeyPool 由宿主加密保管）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthHeader {
    /// 请求头名称（如 `authorization`、`context7_api_key`、`x-api-key`）。
    pub name: String,
    /// KeyPool 名称。
    pub pool: String,
    /// 是否自动附加 `Bearer ` 前缀。
    pub bearer: bool,
}

/// 一个上游 MCP 服务。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Server {
    /// id。
    pub id: String,
    /// 展示名。
    pub label: String,
    /// Streamable HTTP 端点。
    pub url: String,
    /// 鉴权 KeyPool（`Authorization: Bearer`，向下兼容单头配置）。
    pub auth_pool: Option<String>,
    /// 多请求头鉴权声明（支持自定义请求头名及可选 `Bearer ` 前缀）。
    pub auth_headers: Vec<AuthHeader>,
}

impl Server {
    /// 归一化后的全部鉴权请求头（同时兼容 `auth_headers` 与旧版 `auth_pool`，且不重复发送 `authorization`）。
    pub fn resolved_auth_headers(&self) -> Vec<AuthHeader> {
        let mut out = Vec::new();
        let mut has_authorization = false;
        for h in &self.auth_headers {
            let name = h.name.trim().to_ascii_lowercase();
            let pool = h.pool.trim();
            if name.is_empty() || pool.is_empty() {
                continue;
            }
            if name == "authorization" {
                has_authorization = true;
            }
            out.push(AuthHeader {
                name,
                pool: pool.to_string(),
                bearer: h.bearer,
            });
        }
        if let Some(pool) = self
            .auth_pool
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
            && !has_authorization
        {
            out.push(AuthHeader {
                name: "authorization".to_string(),
                pool: pool.to_string(),
                bearer: true,
            });
        }
        out
    }
}

/// 对等节点分配记录 id 的前缀。
pub const PEER_PREFIX: &str = "peer:";

/// 对等节点在三维矩阵里的分配 id（`peer:<peer_id>`）。
pub fn peer_assignment_id(peer: &str) -> String {
    format!("{PEER_PREFIX}{peer}")
}

/// 全部服务（纯函数）。与内置搜索工具重名、或占用对等节点前缀 `peer:` 的服务被忽略。
pub fn servers(settings: &Value) -> Vec<Server> {
    settings
        .get("servers")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|s| {
                    let id = s.get("id")?.as_str()?.trim().to_string();
                    if id.is_empty() || search::is_builtin(&id) || id.starts_with(PEER_PREFIX) {
                        return None;
                    }
                    let url = s.get("url")?.as_str()?.trim().to_string();
                    if url.is_empty() {
                        return None;
                    }
                    let label = s
                        .get("label")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|l| !l.is_empty())
                        .unwrap_or(&id)
                        .to_string();
                    let auth_headers = s
                        .get("auth_headers")
                        .and_then(Value::as_array)
                        .map(|list| {
                            list.iter()
                                .filter_map(|item| {
                                    let name = item
                                        .get("name")
                                        .and_then(Value::as_str)?
                                        .trim()
                                        .to_ascii_lowercase();
                                    let pool = item
                                        .get("pool")
                                        .and_then(Value::as_str)?
                                        .trim()
                                        .to_string();
                                    if name.is_empty() || pool.is_empty() {
                                        return None;
                                    }
                                    Some(AuthHeader {
                                        name,
                                        pool,
                                        bearer: item
                                            .get("bearer")
                                            .and_then(Value::as_bool)
                                            .unwrap_or(false),
                                    })
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    Some(Server {
                        label,
                        url,
                        auth_pool: s
                            .get("auth_pool")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|p| !p.is_empty())
                            .map(str::to_string),
                        auth_headers,
                        id,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// 某个服务的分配；未配置时为「全局默认、静态常驻」。
pub fn assignment(settings: &Value, server: &str) -> Assignment {
    assignments_of(settings)
        .into_iter()
        .find(|a| a.id == server)
        .unwrap_or(Assignment {
            id: server.to_string(),
            label: server.to_string(),
            enabled: true,
            targets: Targets::Global,
            load_mode: LoadMode::Static,
        })
}

/// 对某个 Agent 可见的服务及其加载模式。
pub fn visible_servers(settings: &Value, agent: Option<&str>) -> Vec<(Server, LoadMode)> {
    servers(settings)
        .into_iter()
        .filter_map(|s| {
            let a = assignment(settings, &s.id);
            a.visible_to(agent).then_some((s, a.load_mode))
        })
        .collect()
}

/// 某个对等节点的分配；未配置时默认不可见（需在矩阵里显式开启并勾选 Agent）。
pub fn peer_assignment(settings: &Value, peer: &str) -> Assignment {
    let id = peer_assignment_id(peer);
    assignments_of(settings)
        .into_iter()
        .find(|a| a.id == id)
        .unwrap_or(Assignment {
            label: peer.to_string(),
            id,
            enabled: false,
            targets: Targets::Global,
            load_mode: LoadMode::Static,
        })
}

/// 宿主经 `ctx.peers` 下发的一个对等节点（只含对端**自有**工具，宿主已按安全域与在线态过滤）。
#[derive(Debug, Clone, PartialEq)]
pub struct PeerTools {
    /// 本机为该节点起的别名 id。
    pub id: String,
    /// 展示名。
    pub label: String,
    /// 对端导出的工具（`name` / `description` / `suggested_load_mode` / `input_schema`）。
    pub tools: Vec<Value>,
}

/// 解析 `ctx.peers`（缺失或格式不对时为空）。
pub fn parse_peers(ctx: &Value) -> Vec<PeerTools> {
    ctx.get("peers")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|p| {
                    let id = p.get("id")?.as_str()?.to_string();
                    Some(PeerTools {
                        label: p
                            .get("name")
                            .and_then(Value::as_str)
                            .filter(|n| !n.is_empty())
                            .unwrap_or(&id)
                            .to_string(),
                        tools: p
                            .get("tools")
                            .and_then(Value::as_array)
                            .cloned()
                            .unwrap_or_default(),
                        id,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// 按三维矩阵生成对某个 Agent 可见的对等节点工具条目（纯函数）。
///
/// 条目 id 为 `peer:<peer_id>::<tool>`，并带 `peer: {id, tool}` 供宿主单跳转发；静态条目直出 Schema。
pub fn peer_entries(settings: &Value, agent: Option<&str>, peers: &[PeerTools]) -> Vec<Value> {
    let visible: Vec<(&PeerTools, LoadMode)> = peers
        .iter()
        .filter_map(|p| {
            let a = peer_assignment(settings, &p.id);
            a.visible_to(agent).then_some((p, a.load_mode))
        })
        .collect();
    let local_prefixes: Vec<String> = servers(settings)
        .iter()
        .map(|s| format!("{}__", s.id))
        .collect();
    let mut counts: std::collections::BTreeMap<&str, usize> = std::collections::BTreeMap::new();
    for (p, _) in &visible {
        for t in &p.tools {
            *counts.entry(str_of(t, "name")).or_default() += 1;
        }
    }
    let mut out = Vec::new();
    for (p, mode) in visible {
        for t in &p.tools {
            let native = str_of(t, "name");
            if native.is_empty() {
                continue;
            }
            let clash = search::is_builtin(native)
                || local_prefixes
                    .iter()
                    .any(|pre| native.starts_with(pre.as_str()))
                || counts.get(native).copied().unwrap_or(0) > 1;
            let name = if clash {
                tool_name(&p.id, native)
            } else {
                native.to_string()
            };
            let mut e = json!({
                "id": format!("{}::{native}", peer_assignment_id(&p.id)),
                "name": name,
                "description": format!("[{}] {}", p.label, str_of(t, "description")),
                "load_mode": mode,
                "peer": {"id": p.id, "tool": native},
            });
            if mode == LoadMode::Static {
                e["input_schema"] = t
                    .get("input_schema")
                    .filter(|v| !v.is_null())
                    .cloned()
                    .unwrap_or_else(|| json!({"type": "object"}));
            }
            out.push(e);
        }
    }
    out
}

/// MCP 工具名只允许 `[A-Za-z0-9_-]`。
pub fn tool_name(server: &str, tool: &str) -> String {
    format!("{server}__{tool}")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .take(64)
        .collect()
}

/// 拆分工具 id `<server>::<tool>`。
pub fn split_id(id: &str) -> Option<(&str, &str)> {
    id.split_once("::")
}

/// 从 JSON 或 SSE 响应正文里取出 JSON-RPC 响应。
pub fn parse_rpc_body(raw: &[u8]) -> Option<Value> {
    if let Ok(v) = serde_json::from_slice::<Value>(raw) {
        return Some(v);
    }
    let text = String::from_utf8_lossy(raw);
    text.lines()
        .filter_map(|l| l.strip_prefix("data:").map(str::trim))
        .filter_map(|d| serde_json::from_str::<Value>(d).ok())
        .find(|v| v.get("result").is_some() || v.get("error").is_some())
}

/// 目录条目（纯函数）。
pub fn entry(server: &Server, mode: LoadMode, tool: &Value) -> Value {
    let name = str_of(tool, "name");
    let mut e = json!({
        "id": format!("{}::{name}", server.id),
        "name": tool_name(&server.id, name),
        "description": format!("[{}] {}", server.label, str_of(tool, "description")),
        "load_mode": mode,
    });
    if mode == LoadMode::Static {
        e["input_schema"] = tool
            .get("inputSchema")
            .cloned()
            .unwrap_or_else(|| json!({"type": "object"}));
    }
    e
}

/// 设置页（MasterDetail：左侧服务，右侧分发与加载）。
pub fn describe(settings: &Value) -> Value {
    let rows: Vec<Value> = servers(settings)
        .iter()
        .map(|s| {
            let a = assignment(settings, &s.id);
            let who = match &a.targets {
                Targets::Global => "全局默认".to_string(),
                Targets::Specific { agents } => format!("{} 款工具", agents.len()),
                _ => "—".to_string(),
            };
            json!([
                s.label,
                s.url,
                who,
                if a.load_mode == LoadMode::Dynamic {
                    "按需加载"
                } else {
                    "常驻加载"
                }
            ])
        })
        .collect();
    let peer_rows: Vec<Value> = assignments_of(settings)
        .into_iter()
        .filter_map(|a| {
            let peer = a.id.strip_prefix(PEER_PREFIX)?.to_string();
            let who = match &a.targets {
                Targets::Global => "全局默认".to_string(),
                Targets::Specific { agents } => format!("{} 款工具", agents.len()),
                _ => "—".to_string(),
            };
            Some(json!([
                peer,
                if a.enabled { "已启用" } else { "未启用" },
                who,
                if a.load_mode == LoadMode::Dynamic {
                    "按需加载"
                } else {
                    "常驻加载"
                }
            ]))
        })
        .collect();
    json!({"layout": "master_detail", "nodes": [
        {"type": "table", "columns": ["服务", "地址", "可用工具", "加载方式"], "rows": rows},
        {"type": "section", "title": "远程服务器工具（未勾选的服务器默认不加载）", "children": [
            {"type": "table", "columns": ["远程服务器", "状态", "可用工具", "加载方式"], "rows": peer_rows}
        ]},
        {"type": "section", "title": "联网搜索（web_search / fetch）", "children": [
            {"type": "table", "columns": ["搜索源", "类型", "密钥标识", "能力"], "rows": search::describe_rows(settings)}
        ]}
    ]})
}

zenpie_plugin::abi_section!("mcp-hub-plugin");
zenpie_plugin::export!("mcp-hub", "discover-catalog", discover_catalog);
zenpie_plugin::export!("mcp-hub", "load-tool-schema", load_tool_schema);
zenpie_plugin::export!("mcp-hub", "call-tool", call_tool);
zenpie_plugin::export!("ui-decl", "describe", ui_describe);
zenpie_plugin::export!("ui-decl", "render-view", ui_describe);
zenpie_plugin::export!("ui-decl", "invoke-action", invoke_action);

#[cfg(target_arch = "wasm32")]
mod wasm {
    use super::*;
    use zenpie_plugin::guest::host;
    use zenpie_plugin::{PluginError, result};
    use zenpie_plugins_kit::wasm::{http, settings};
    use zenpie_plugins_kit::{header, header_value, key_outcome, retry_after_ms};

    /// 一次 JSON-RPC 往返（含 initialize 会话）。
    fn rpc(server: &Server, method: &str, params: Value) -> Result<Value, PluginError> {
        let mut base = vec![
            header("content-type", "application/json"),
            header("accept", "application/json, text/event-stream"),
        ];
        let mut leases: Vec<(String, String)> = Vec::new();
        for auth in server.resolved_auth_headers() {
            let (key_id, secret) = host::keypool_acquire(&auth.pool)?;
            let value = if auth.bearer {
                format!("Bearer {secret}")
            } else {
                secret
            };
            base.push(header(&auth.name, &value));
            leases.push((auth.pool, key_id));
        }
        let report_leases = |status: u16, resp_headers: &Value| {
            let (outcome, retry_after) = key_outcome(status, retry_after_ms(resp_headers));
            for (pool, key_id) in &leases {
                host::keypool_report(pool, key_id, outcome, retry_after);
            }
        };
        let send =
            |headers: Vec<Value>, body: Value| -> Result<(u16, Value, Vec<u8>), PluginError> {
                http(
                    "POST",
                    &server.url,
                    headers,
                    Some(&serde_json::to_vec(&body).unwrap_or_default()),
                    30_000,
                )
            };
        let init = json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {
            "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "zenpie-mcp-hub", "version": env!("CARGO_PKG_VERSION")}
        }});
        let (status, h, _) = match send(base.clone(), init) {
            Ok(resp) => resp,
            Err(e) => {
                report_leases(503, &Value::Null);
                return Err(e);
            }
        };
        if status >= 400 {
            report_leases(status, &h);
            return Err(PluginError::new(
                if status == 401 || status == 403 {
                    "unauthorized"
                } else {
                    "internal"
                },
                format!("{} initialize 返回 {status}", server.id),
            ));
        }
        let mut headers = base;
        if let Some(sid) = header_value(&h, "mcp-session-id") {
            headers.push(header("mcp-session-id", &sid));
        }
        let _ = send(
            headers.clone(),
            json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        );
        let (status, resp_h, raw) = match send(
            headers,
            json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}),
        ) {
            Ok(resp) => resp,
            Err(e) => {
                report_leases(503, &Value::Null);
                return Err(e);
            }
        };
        report_leases(status, &resp_h);
        if status >= 400 {
            return Err(PluginError::new(
                if status == 401 || status == 403 {
                    "unauthorized"
                } else {
                    "internal"
                },
                format!("{} {method} 返回 {status}", server.id),
            ));
        }
        let v =
            parse_rpc_body(&raw).ok_or_else(|| PluginError::internal("上游响应不是 JSON-RPC"))?;
        if let Some(err) = v.get("error") {
            return Err(PluginError::internal(format!(
                "{}: {}",
                server.id,
                str_of(err, "message")
            )));
        }
        Ok(v.get("result").cloned().unwrap_or(Value::Null))
    }

    fn agent_of(ctx: &Value) -> Option<String> {
        ctx.get("agent")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    }

    pub fn discover_catalog(args: Value) -> Option<Value> {
        let s = settings("default");
        let ctx = &args["ctx"];
        let include_dynamic = ctx
            .get("include_dynamic")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let agent = agent_of(ctx);
        let mut out = Vec::new();
        for (server, mode) in visible_servers(&s, agent.as_deref()) {
            if mode == LoadMode::Dynamic && !include_dynamic {
                out.push(json!({"id": format!("{}::*", server.id), "name": server.id, "description": server.label,
                                "load_mode": mode, "placeholder": true}));
                continue;
            }
            match rpc(&server, "tools/list", json!({})) {
                Ok(r) => {
                    for t in r
                        .get("tools")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default()
                    {
                        out.push(entry(&server, mode, &t));
                    }
                }
                // 单个上游故障不影响其它服务
                Err(e) => host::log(3, &format!("{} 不可用：{e}", server.id)),
            }
        }
        // 内置搜索工具：不连接任何上游，动态模式也直接给条目（Schema 命中后经 load-tool-schema 展开）
        for (tool, mode) in search::visible_tools(&s, agent.as_deref()) {
            out.push(search::entry(tool, mode));
        }
        // 对等节点自有工具：只按矩阵过滤与命名，调用由宿主单跳转发
        out.extend(peer_entries(&s, agent.as_deref(), &parse_peers(ctx)));
        result(Ok(Value::Array(out)))
    }

    fn find(args: &Value) -> Result<(Server, String), PluginError> {
        let s = settings("default");
        let (server_id, tool) = split_id(str_of(args, "tool-id"))
            .ok_or_else(|| PluginError::invalid_input("tool-id 格式应为 <server>::<tool>"))?;
        let server = visible_servers(&s, agent_of(&args["ctx"]).as_deref())
            .into_iter()
            .map(|(sv, _)| sv)
            .find(|sv| sv.id == server_id)
            .ok_or_else(|| PluginError::new("capability-denied", "该服务对当前 Agent 不可见"))?;
        Ok((server, tool.to_string()))
    }

    /// 内置搜索工具对当前 Agent 是否可见；不可见与不存在返回同一错误，不泄露工具是否存在（§5）。
    fn builtin_visible(
        args: &Value,
        tool: &str,
        from_inference: bool,
    ) -> Result<Value, PluginError> {
        let s = settings("default");
        let agent = agent_of(&args["ctx"]);
        let allowed = if tool == search::WEB_SEARCH && from_inference {
            search::can_run_from_inference(&s, agent.as_deref())
        } else {
            search::visible_tools(&s, agent.as_deref())
                .iter()
                .any(|(t, _)| *t == tool)
        };
        if allowed {
            Ok(s)
        } else {
            Err(PluginError::invalid_input(format!("未知工具 {tool}")))
        }
    }

    fn peer_forwarded_by_host() -> PluginError {
        PluginError::unsupported("远程服务器工具由主程序直接转发，工具中心不单独直连")
    }

    pub fn load_tool_schema(args: Value) -> Option<Value> {
        let id = str_of(&args, "tool-id");
        if id.starts_with(PEER_PREFIX) {
            return result(Err(peer_forwarded_by_host()));
        }
        if search::is_builtin(id) {
            return result(builtin_visible(&args, id, false).map(|_| search::schema(id)));
        }
        result((|| {
            let (server, tool) = find(&args)?;
            let r = rpc(&server, "tools/list", json!({}))?;
            r.get("tools")
                .and_then(Value::as_array)
                .and_then(|a| a.iter().find(|t| str_of(t, "name") == tool))
                .and_then(|t| t.get("inputSchema").cloned())
                .ok_or_else(|| PluginError::invalid_input(format!("工具 {tool} 不存在")))
        })())
    }

    pub fn call_tool(args: Value) -> Option<Value> {
        let id = str_of(&args, "tool-id");
        if id.starts_with(PEER_PREFIX) {
            return result(Err(peer_forwarded_by_host()));
        }
        if search::is_builtin(id) {
            let from_inference = args
                .pointer("/ctx/from_inference")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let now_unix_secs = args
                .pointer("/ctx/now_unix_secs")
                .or_else(|| args.pointer("/args/now_unix_secs"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            return result((|| {
                let s = builtin_visible(&args, id, from_inference)?;
                if id != search::WEB_SEARCH {
                    return search::wasm::run_fetch(&s, &args["args"]);
                }
                let has_sources = !search::sources(&s).is_empty();
                let mcp_fallback = search::resolve_mcp_tool(&s);
                if has_sources {
                    match search::wasm::run_search(&s, &args["args"], now_unix_secs) {
                        Ok(out) => Ok(out),
                        Err(err) => {
                            if let Some((server, tool)) = mcp_fallback {
                                return rpc(
                                    &server,
                                    "tools/call",
                                    json!({"name": tool, "arguments": args["args"]}),
                                )
                                .map_err(|re| {
                                    PluginError::new(
                                        &err.code,
                                        format!(
                                            "{}；mcp_tool 回退失败：{}",
                                            err.message, re.message
                                        ),
                                    )
                                });
                            }
                            Err(err)
                        }
                    }
                } else if let Some((server, tool)) = mcp_fallback {
                    rpc(
                        &server,
                        "tools/call",
                        json!({"name": tool, "arguments": args["args"]}),
                    )
                } else if search::mcp_tool(&s).is_some() {
                    Err(PluginError::invalid_input(
                        "search.mcp_tool 指向的服务未在 servers 中配置",
                    ))
                } else {
                    search::wasm::run_search(&s, &args["args"], now_unix_secs)
                }
            })());
        }
        result((|| {
            let (server, tool) = find(&args)?;
            rpc(
                &server,
                "tools/call",
                json!({"name": tool, "arguments": args["args"]}),
            )
        })())
    }

    pub fn ui_describe(_: Value) -> Option<Value> {
        result(Ok(describe(&settings("default"))))
    }

    pub fn invoke_action(args: Value) -> Option<Value> {
        let action = str_of(&args, "action");
        match action {
            "registry-capabilities" => result(Ok(registry::capabilities_json())),
            "registry-sources" => result(registry::wasm::sources_info()),
            "registry-search" => result(registry::wasm::search(&args)),
            "registry-preview" => result(registry::wasm::preview(&args)),
            "test-server" => {
                let server_id = str_of(&args, "server_id");
                let s = settings("default");
                let Some(server) = servers(&s).into_iter().find(|sv| sv.id == server_id) else {
                    return result(Err(PluginError::invalid_input(format!(
                        "未知 MCP 服务 `{server_id}`"
                    ))));
                };
                result(rpc(&server, "tools/list", json!({})).map(|r| {
                    let tool_count = r.get("tools").and_then(Value::as_array).map_or(0, Vec::len);
                    json!({"tool_count": tool_count})
                }))
            }
            _ => result(Err(PluginError::unsupported(format!(
                "mcp-hub 不支持界面动作 `{action}`"
            )))),
        }
    }
}

#[cfg(target_arch = "wasm32")]
use wasm::{call_tool, discover_catalog, invoke_action, load_tool_schema, ui_describe};

#[cfg(not(target_arch = "wasm32"))]
fn discover_catalog(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn load_tool_schema(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn call_tool(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn ui_describe(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn invoke_action(_: Value) -> Option<Value> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> Value {
        json!({
            "servers": [
                {"id": "ctx7", "label": "Context7", "url": "https://mcp.context7.com/mcp"},
                {"id": "gh", "url": "https://api.githubcopilot.com/mcp"},
                {"id": "off", "url": "https://x"},
                {"id": "web_search", "url": "https://shadow"}
            ],
            "assignments": [
                {"id": "ctx7", "targets": {"mode": "specific", "agents": ["claude"]}, "load_mode": "dynamic"},
                {"id": "off", "enabled": false}
            ]
        })
    }

    #[test]
    fn visibility_and_modes() {
        let s = settings();
        let claude: Vec<(String, LoadMode)> = visible_servers(&s, Some("claude"))
            .into_iter()
            .map(|(sv, m)| (sv.id, m))
            .collect();
        assert_eq!(
            claude,
            [
                ("ctx7".to_string(), LoadMode::Dynamic),
                ("gh".to_string(), LoadMode::Static)
            ]
        );
        let codex: Vec<String> = visible_servers(&s, Some("codex"))
            .into_iter()
            .map(|(sv, _)| sv.id)
            .collect();
        assert_eq!(
            codex,
            ["gh"],
            "未勾选的 Agent 看不到 ctx7，停用的服务谁也看不到"
        );
        assert!(
            servers(&s).iter().all(|sv| sv.id != "web_search"),
            "上游服务不得冒用内置搜索工具 id"
        );
    }

    #[test]
    fn naming_entries_and_sse_parsing() {
        assert_eq!(
            tool_name("ctx7", "resolve.library id"),
            "ctx7__resolve_library_id"
        );
        assert_eq!(split_id("ctx7::resolve"), Some(("ctx7", "resolve")));
        let sv = &servers(&settings())[0];
        let st = entry(
            sv,
            LoadMode::Static,
            &json!({"name": "a", "description": "d", "inputSchema": {"type": "object"}}),
        );
        assert_eq!(st["input_schema"], json!({"type": "object"}));
        let dy = entry(sv, LoadMode::Dynamic, &json!({"name": "a"}));
        assert!(dy.get("input_schema").is_none(), "动态条目不直出 Schema");
        let sse =
            b"event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"tools\":[]}}\n\n";
        assert_eq!(
            parse_rpc_body(sse).expect("sse")["result"],
            json!({"tools": []})
        );
        assert_eq!(
            describe(&settings())["nodes"].as_array().map(Vec::len),
            Some(3)
        );
    }

    fn peers() -> Vec<PeerTools> {
        parse_peers(&json!({"peers": [
            {"id": "corp-gpu", "name": "公司机房", "tools": [
                {"name": "jira_lookup", "description": "Jira", "suggested_load_mode": "static", "input_schema": {"type": "object", "properties": {"q": {"type": "string"}}}},
                {"name": "web_search", "description": "corp search"},
                {"name": "ctx7__resolve", "description": "shadow"},
                {"name": "shared", "description": "a"}
            ]},
            {"id": "cloud-hk", "tools": [
                {"name": "shared", "description": "b"},
                {"name": "fetch"}
            ]}
        ]}))
    }

    #[test]
    fn peers_are_invisible_until_assigned() {
        let s = settings();
        assert!(peer_entries(&s, Some("claude"), &peers()).is_empty());
        assert!(!peer_assignment(&s, "corp-gpu").enabled);
        assert_eq!(peers()[1].label, "cloud-hk", "缺省展示名取 id");
    }

    #[test]
    fn peer_matrix_targets_modes_and_names() {
        let mut s = settings();
        s["assignments"] = json!([
            {"id": "peer:corp-gpu", "targets": {"mode": "specific", "agents": ["claude"]}, "load_mode": "static"},
            {"id": "peer:cloud-hk", "load_mode": "dynamic"}
        ]);
        let claude = peer_entries(&s, Some("claude"), &peers());
        let names: Vec<&str> = claude.iter().filter_map(|e| e["name"].as_str()).collect();
        assert_eq!(
            names,
            [
                "jira_lookup",
                "corp-gpu__web_search",
                "corp-gpu__ctx7__resolve",
                "corp-gpu__shared",
                "cloud-hk__shared",
                "cloud-hk__fetch"
            ],
            "与内置工具、本机上游前缀或其他节点同名时加节点前缀，否则保留原名"
        );
        let jira = &claude[0];
        assert_eq!(jira["id"], "peer:corp-gpu::jira_lookup");
        assert_eq!(
            jira["peer"],
            json!({"id": "corp-gpu", "tool": "jira_lookup"})
        );
        assert_eq!(jira["input_schema"]["properties"]["q"]["type"], "string");
        assert_eq!(jira["description"], "[公司机房] Jira");
        let dynamic = claude
            .iter()
            .find(|e| e["peer"]["id"] == "cloud-hk")
            .expect("hk");
        assert_eq!(dynamic["load_mode"], "dynamic");
        assert!(
            dynamic.get("input_schema").is_none(),
            "动态条目不直出 Schema"
        );

        let codex = peer_entries(&s, Some("codex"), &peers());
        let names: Vec<&str> = codex.iter().filter_map(|e| e["name"].as_str()).collect();
        assert_eq!(
            names,
            ["shared", "cloud-hk__fetch"],
            "未勾选的 Agent 看不到 corp-gpu；没有冲突时恢复原名"
        );
        assert!(
            describe(&s).to_string().contains("远程服务器工具"),
            "设置页列出远程服务器工具分配"
        );
    }

    #[test]
    fn upstream_servers_cannot_squat_peer_prefix() {
        let s = json!({"servers": [{"id": "peer:corp-gpu", "url": "https://x"}]});
        assert!(servers(&s).is_empty());
    }

    #[test]
    fn server_auth_headers_support_custom_headers_and_deduplicate_legacy_auth_pool() {
        let s = json!({
            "servers": [
                {
                    "id": "legacy",
                    "url": "https://mcp.example.com/a",
                    "auth_pool": "legacy"
                },
                {
                    "id": "custom",
                    "url": "https://mcp.context7.com/mcp",
                    "auth_headers": [
                        {"name": "CONTEXT7_API_KEY", "pool": "mcp-custom-0", "bearer": false},
                        {"name": "X-Tenant", "pool": "mcp-custom-1", "bearer": false}
                    ]
                },
                {
                    "id": "both",
                    "url": "https://mcp.example.com/b",
                    "auth_pool": "both",
                    "auth_headers": [
                        {"name": "Authorization", "pool": "both", "bearer": true}
                    ]
                }
            ]
        });
        let list = servers(&s);
        assert_eq!(list.len(), 3);
        assert_eq!(
            list[0].resolved_auth_headers(),
            vec![AuthHeader {
                name: "authorization".into(),
                pool: "legacy".into(),
                bearer: true,
            }]
        );
        assert_eq!(
            list[1].resolved_auth_headers(),
            vec![
                AuthHeader {
                    name: "context7_api_key".into(),
                    pool: "mcp-custom-0".into(),
                    bearer: false,
                },
                AuthHeader {
                    name: "x-tenant".into(),
                    pool: "mcp-custom-1".into(),
                    bearer: false,
                }
            ]
        );
        assert_eq!(
            list[2].resolved_auth_headers(),
            vec![AuthHeader {
                name: "authorization".into(),
                pool: "both".into(),
                bearer: true,
            }],
            "auth_pool 与 auth_headers 同指 authorization 时不得重复发送"
        );
    }

    #[test]
    fn builtin_web_search_and_fetch_follow_user_static_or_dynamic_load_mode() {
        let s = json!({
            "search": {"sources": [{"id": "anysearch", "kind": "anysearch"}]},
            "assignments": [
                {"id": "web_search", "enabled": true, "targets": {"mode": "specific", "agents": ["claude"]}, "load_mode": "dynamic"},
                {"id": "fetch", "enabled": true, "targets": {"mode": "specific", "agents": ["claude"]}, "load_mode": "static"}
            ]
        });
        let vis = search::visible_tools(&s, Some("claude"));
        assert_eq!(
            vis,
            vec![
                (search::WEB_SEARCH, LoadMode::Dynamic),
                (search::FETCH, LoadMode::Static)
            ]
        );
        let ws_entry = search::entry(search::WEB_SEARCH, LoadMode::Dynamic);
        assert_eq!(ws_entry["load_mode"], "dynamic");
        assert!(
            ws_entry.get("input_schema").is_none(),
            "动态模式下不直出 Schema，等待 zenpie_find_tools 命中后按需展开"
        );
        let fetch_entry = search::entry(search::FETCH, LoadMode::Static);
        assert_eq!(fetch_entry["load_mode"], "static");
        assert!(
            fetch_entry.get("input_schema").is_some(),
            "静态模式下直接在 tools/list 暴露完整 Schema"
        );
        assert!(
            search::entry(search::FETCH, LoadMode::Dynamic)
                .get("input_schema")
                .is_none()
        );
        assert!(
            search::description(search::FETCH)
                .to_lowercase()
                .contains("web_fetch")
        );
    }

    #[test]
    fn servers_trim_whitespace_and_reject_empty_id_or_url() {
        let s = json!({
            "servers": [
                {"id": "  ctx7  ", "label": "   ", "url": "  https://mcp.context7.com/mcp  "},
                {"id": "   ", "url": "https://empty-id.example"},
                {"id": "no-url", "url": "   "}
            ]
        });
        let list = servers(&s);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, "ctx7");
        assert_eq!(list[0].label, "ctx7");
        assert_eq!(list[0].url, "https://mcp.context7.com/mcp");
    }
}
