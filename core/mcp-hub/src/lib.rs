//! `mcp-hub`：唯一 MCP 总控（`mcp` 独占槽位），纯 MCP 目录聚合与三维矩阵分发引擎。
//!
//! 本插件**不包含**任何硬编码搜索引擎或媒体厂商实现；所有本地功能工具（如 `tools-web-search`、
//! `tools-media-gen` 等 `Slot::Tools` 插件）均由宿主经 `ctx.plugin_tools` 注入本插件，与远程 MCP 服务、
//! 联邦对等节点工具共享同一套三维分配矩阵（启用 × 目标 AI 工具 × 常驻/按需加载）。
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
//!   "assignments": [
//!     {"id": "context7", "targets": {"mode": "specific", "agents": ["claude"]}, "load_mode": "dynamic"},
//!     {"id": "tool:tools-web-search::web_search", "enabled": true, "targets": {"mode": "global"}, "load_mode": "dynamic"},
//!     {"id": "tool:tools-media-gen", "enabled": true, "targets": {"mode": "specific", "agents": ["claude"]}, "load_mode": "static"}
//!   ]
//! }
//! ```
//!
//! - **远程 MCP 服务**：Streamable HTTP（JSON 或 SSE 响应），每次操作先 `initialize` 取会话；
//!   `static` 服务拉取完整工具，`dynamic` 服务在 `include_dynamic` 为假时只返回占位条目；
//!   工具命名 `<server>__<tool>`，id 为 `<server>::<tool>`；
//! - **插件反射工具（`ctx.plugin_tools`）**：宿主汇总所有已启用 `Slot::Tools` 插件声明的工具并随
//!   `discover-catalog` 下发。分配优先级：`tool:<plugin_id>::<name>` → `tool:<plugin_id>` → 兼容裸名 `<name>`；
//!   未配置分配记录时**默认关闭**（`enabled: false`，满足底层强隔离原则），`static` 条目直出 Schema，
//!   `dynamic` 条目仅经 `zenpie_find_tools` 命中后再由宿主向对应插件展开 Schema；调用由宿主直达该插件。
//! - **对等节点工具（`ctx.peers`）**：按分配记录 `peer:<peer_id>` 过滤，未配置时默认关闭，调用由宿主单跳转发。

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};
use zenpie_decl::{Assignment, LoadMode, Targets, assignments_of};
use zenpie_plugins_kit::str_of;

pub use zenpie_plugins_kit::net;

pub mod registry;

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
/// `Slot::Tools` 插件反射工具分配记录 id 的前缀。
pub const TOOL_PREFIX: &str = "tool:";

/// 对等节点在三维矩阵里的分配 id（`peer:<peer_id>`）。
pub fn peer_assignment_id(peer: &str) -> String {
    format!("{PEER_PREFIX}{peer}")
}

/// `Slot::Tools` 插件整组分配 id（`tool:<plugin_id>`）。
pub fn plugin_assignment_id(plugin_id: &str) -> String {
    format!("{TOOL_PREFIX}{plugin_id}")
}

/// `Slot::Tools` 单个工具分配 / 目录条目 id（`tool:<plugin_id>::<tool>`）。
pub fn plugin_tool_id(plugin_id: &str, tool: &str) -> String {
    format!("{TOOL_PREFIX}{plugin_id}::{tool}")
}

/// 全部远程 MCP 服务（纯函数）。占用 `peer:` 或 `tool:` 保留前缀的条目被忽略。
pub fn servers(settings: &Value) -> Vec<Server> {
    settings
        .get("servers")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|s| {
                    let id = s.get("id")?.as_str()?.trim().to_string();
                    if id.is_empty() || id.starts_with(PEER_PREFIX) || id.starts_with(TOOL_PREFIX) {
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

/// 某个远程服务的分配；未配置时为「全局默认、静态常驻」。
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

/// 对某个 Agent 可见的远程 MCP 服务及其加载模式。
pub fn visible_servers(settings: &Value, agent: Option<&str>) -> Vec<(Server, LoadMode)> {
    servers(settings)
        .into_iter()
        .filter_map(|s| {
            let a = assignment(settings, &s.id);
            a.visible_to(agent).then_some((s, a.load_mode))
        })
        .collect()
}

/// 宿主经 `ctx.plugin_tools` 注入的一条 `Slot::Tools` 插件工具描述。
#[derive(Debug, Clone, PartialEq)]
pub struct ReflectedPluginTool {
    /// 所属 `Slot::Tools` 插件 id（如 `tools-web-search`、`tools-media-gen`）。
    pub plugin_id: String,
    /// 宿主规范化的目录条目 id（`tool:<plugin_id>::<name>`）。
    pub tool_id: String,
    /// 工具原生名称（如 `web_search`、`generate_image`）。
    pub name: String,
    /// 可选展示标题。
    pub title: Option<String>,
    /// 工具说明。
    pub description: String,
    /// 可选 JSON Schema（静态模式直出，动态模式由宿主按需调用 `load-tool-schema`）。
    pub input_schema: Option<Value>,
    /// 可选 MCP 工具注解（如 `readOnlyHint` / `openWorldHint`）。
    pub annotations: Option<Value>,
    /// 可选分类标签（如 `search` / `media`）。
    pub category: Option<String>,
}

/// 解析 `ctx.plugin_tools`（缺失或格式不对时为空）。
pub fn parse_plugin_tools(ctx: &Value) -> Vec<ReflectedPluginTool> {
    ctx.get("plugin_tools")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let plugin_id = str_of(item, "plugin_id").trim().to_string();
                    let name = str_of(item, "name").trim().to_string();
                    if plugin_id.is_empty() || name.is_empty() {
                        return None;
                    }
                    let raw_tool_id = str_of(item, "tool_id").trim();
                    let tool_id = if raw_tool_id.starts_with(TOOL_PREFIX) {
                        raw_tool_id.to_string()
                    } else {
                        plugin_tool_id(&plugin_id, &name)
                    };
                    let title = item
                        .get("title")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let description = str_of(item, "description").trim().to_string();
                    let input_schema = item
                        .get("input_schema")
                        .or_else(|| item.get("inputSchema"))
                        .filter(|v| v.is_object())
                        .cloned();
                    let annotations = item.get("annotations").filter(|v| v.is_object()).cloned();
                    let category = item
                        .get("category")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    Some(ReflectedPluginTool {
                        plugin_id,
                        tool_id,
                        name,
                        title,
                        description,
                        input_schema,
                        annotations,
                        category,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// 查询某条 `Slot::Tools` 反射工具的分配记录；未配置时默认关闭（`enabled: false`）。
///
/// 匹配优先级：
/// 1. 精确单工具分配 `tool:<plugin_id>::<name>`；
/// 2. 整插件分配 `tool:<plugin_id>`；
/// 3. 兼容存量配置中的裸工具名 `<name>`（例如升级前保存的 `web_search` / `fetch` 分配）。
pub fn plugin_tool_assignment(settings: &Value, plugin_id: &str, name: &str) -> Assignment {
    let list = assignments_of(settings);
    let exact = plugin_tool_id(plugin_id, name);
    let group = plugin_assignment_id(plugin_id);
    if let Some(a) = list.iter().find(|a| a.id == exact) {
        return a.clone();
    }
    if let Some(a) = list.iter().find(|a| a.id == group) {
        return a.clone();
    }
    if let Some(a) = list.iter().find(|a| a.id == name) {
        return a.clone();
    }
    Assignment {
        id: exact,
        label: name.to_string(),
        enabled: false,
        targets: Targets::Global,
        load_mode: LoadMode::Static,
    }
}

/// 按三维矩阵生成对某个 Agent 可见的 `Slot::Tools` 反射工具目录条目（纯函数）。
///
/// - 默认保留工具原生名称（如 `web_search`、`generate_image`）；
/// - 与本机远程 MCP 服务前缀 `<server>__` 或其他可见插件工具同名时自动加 `<plugin_id>__<name>` 消歧；
/// - `static` 模式直出 `input_schema`，`dynamic` 模式省略 Schema 交由 `zenpie_find_tools` 按需展开。
pub fn plugin_tool_entries(
    settings: &Value,
    agent: Option<&str>,
    tools: &[ReflectedPluginTool],
) -> Vec<Value> {
    let visible: Vec<(&ReflectedPluginTool, LoadMode)> = tools
        .iter()
        .filter_map(|t| {
            let a = plugin_tool_assignment(settings, &t.plugin_id, &t.name);
            a.visible_to(agent).then_some((t, a.load_mode))
        })
        .collect();
    let local_prefixes: Vec<String> = servers(settings)
        .iter()
        .map(|s| format!("{}__", s.id))
        .collect();
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for (t, _) in &visible {
        *counts.entry(t.name.as_str()).or_default() += 1;
    }
    let mut seen_ids = BTreeSet::new();
    let mut out = Vec::with_capacity(visible.len());
    for (t, mode) in visible {
        if !seen_ids.insert(t.tool_id.as_str()) {
            continue;
        }
        let clash = local_prefixes
            .iter()
            .any(|pre| t.name.starts_with(pre.as_str()))
            || counts.get(t.name.as_str()).copied().unwrap_or(0) > 1;
        let exposed = if clash {
            tool_name(&t.plugin_id, &t.name)
        } else {
            sanitize_tool_segment(&t.name)
        };
        let mut e = json!({
            "id": t.tool_id,
            "name": exposed,
            "description": t.description,
            "load_mode": mode,
            "plugin_tool": {"plugin_id": t.plugin_id, "tool": t.name},
        });
        if let Some(title) = &t.title {
            e["title"] = json!(title);
        }
        if let Some(category) = &t.category {
            e["category"] = json!(category);
        }
        if let Some(annotations) = &t.annotations {
            e["annotations"] = annotations.clone();
        }
        if mode == LoadMode::Static {
            e["input_schema"] = t
                .input_schema
                .clone()
                .unwrap_or_else(|| json!({"type": "object"}));
        }
        out.push(e);
    }
    out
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
/// `reserved_names` 为本机已暴露的插件工具名集合，若同名则自动加 `<peer_id>__` 前缀。
pub fn peer_entries(
    settings: &Value,
    agent: Option<&str>,
    peers: &[PeerTools],
    reserved_names: &BTreeSet<String>,
) -> Vec<Value> {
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
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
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
            let clash = reserved_names.contains(native)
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

fn sanitize_tool_segment(raw: &str) -> String {
    raw.chars()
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

/// MCP 工具名只允许 `[A-Za-z0-9_-]`，最长 64 字符。
pub fn tool_name(server: &str, tool: &str) -> String {
    sanitize_tool_segment(&format!("{server}__{tool}"))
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

/// 远程 MCP 服务目录条目（纯函数）。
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

fn assignment_rows_with_prefix(settings: &Value, prefix: &str) -> Vec<Value> {
    assignments_of(settings)
        .into_iter()
        .filter_map(|a| {
            let stripped = a.id.strip_prefix(prefix)?.to_string();
            let who = match &a.targets {
                Targets::Global => "全局默认".to_string(),
                Targets::Specific { agents } => format!("{} 款工具", agents.len()),
                _ => "—".to_string(),
            };
            Some(json!([
                stripped,
                if a.enabled { "已启用" } else { "未启用" },
                who,
                if a.load_mode == LoadMode::Dynamic {
                    "按需加载"
                } else {
                    "常驻加载"
                }
            ]))
        })
        .collect()
}

/// 设置页（MasterDetail：远程 MCP 服务、插件反射工具、联邦对等节点）。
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
    let tool_rows = assignment_rows_with_prefix(settings, TOOL_PREFIX);
    let peer_rows = assignment_rows_with_prefix(settings, PEER_PREFIX);
    json!({"layout": "master_detail", "nodes": [
        {"type": "table", "columns": ["服务", "地址", "可用工具", "加载方式"], "rows": rows},
        {"type": "section", "title": "插件反射工具（Slot::Tools，未勾选默认不加载）", "children": [
            {"type": "table", "columns": ["插件工具", "状态", "可用工具", "加载方式"], "rows": tool_rows}
        ]},
        {"type": "section", "title": "远程服务器工具（未勾选的服务器默认不加载）", "children": [
            {"type": "table", "columns": ["远程服务器", "状态", "可用工具", "加载方式"], "rows": peer_rows}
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
        // Slot::Tools 插件反射工具：按三维矩阵过滤与命名，Schema 展开和执行由宿主直达对应插件
        let reflected = plugin_tool_entries(&s, agent.as_deref(), &parse_plugin_tools(ctx));
        let reserved_names: BTreeSet<String> = reflected
            .iter()
            .filter_map(|e| e.get("name").and_then(Value::as_str).map(str::to_string))
            .collect();
        out.extend(reflected);
        // 对等节点自有工具：按矩阵过滤与命名，调用由宿主单跳转发
        out.extend(peer_entries(
            &s,
            agent.as_deref(),
            &parse_peers(ctx),
            &reserved_names,
        ));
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

    fn peer_forwarded_by_host() -> PluginError {
        PluginError::unsupported("远程服务器工具由主程序直接转发，工具中心不单独直连")
    }

    fn plugin_tool_forwarded_by_host() -> PluginError {
        PluginError::unsupported(
            "插件工具由主程序直接路由到对应 Slot::Tools 插件，工具中心不单独直连",
        )
    }

    pub fn load_tool_schema(args: Value) -> Option<Value> {
        let id = str_of(&args, "tool-id");
        if id.starts_with(PEER_PREFIX) {
            return result(Err(peer_forwarded_by_host()));
        }
        if id.starts_with(TOOL_PREFIX) {
            return result(Err(plugin_tool_forwarded_by_host()));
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
        if id.starts_with(TOOL_PREFIX) {
            return result(Err(plugin_tool_forwarded_by_host()));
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
mod tests;
