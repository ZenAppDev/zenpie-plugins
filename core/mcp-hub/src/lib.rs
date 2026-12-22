use std::collections::BTreeSet;

use serde_json::{Map, Value};
use zenpie_decl::{Assignment, LoadMode, Targets, assignments_of};
use zenpie_plugins_kit::str_of;

pub use zenpie_plugins_kit::net;

#[macro_use]
mod json_util;
pub(crate) use json_util::*;

pub mod import;
pub mod oauth;
#[cfg(target_arch = "wasm32")]
mod oauth_wasm;
pub mod progressive;
pub mod registry;
pub mod servers_crud;
pub mod ui;

pub use ui::describe;

/// 插件自身版本（与 `plugin.toml` 的 `version` 保持同步）。
pub const PLUGIN_VERSION: &str = "0.0.9";

/// MCP 协议版本（HTTP 与 stdio 统一复用）。
pub const MCP_PROTOCOL_VERSION: &str = "2025-06-18";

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

/// stdio MCP 服务的一条环境变量声明（引用的 KeyPool 由宿主加密保管，运行时解析注入子进程）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvVar {
    /// 环境变量名称（保留大小写，如 `GITHUB_PERSONAL_ACCESS_TOKEN`）。
    pub name: String,
    /// KeyPool 名称。
    pub pool: String,
}

/// 上游 MCP 服务的传输配置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerTransport {
    /// Streamable HTTP（远端 HTTPS 或本机回环 HTTP）。
    Http {
        /// Streamable HTTP 端点。
        url: String,
        /// 鉴权 KeyPool（`Authorization: Bearer`，向下兼容单头配置）。
        auth_pool: Option<String>,
        /// 多请求头鉴权声明（支持自定义请求头名及可选 `Bearer ` 前缀）。
        auth_headers: Vec<AuthHeader>,
        /// 可选 OAuth 2.1 运行时精简配置（启用时自动注入动态 Bearer 令牌）。
        oauth: Option<oauth::OAuthRuntimeConfig>,
    },
    /// 本机 stdio 子进程（由宿主派生并管理握手、超时与清理）。
    Stdio {
        /// 可执行命令或路径。
        command: String,
        /// 命令行参数。
        args: Vec<String>,
        /// 环境变量 KeyPool 引用声明。
        env: Vec<EnvVar>,
        /// 可选单次调用超时（毫秒，由宿主钳制至 `1..=30_000`）。
        timeout_ms: Option<u64>,
    },
}

/// 一个上游 MCP 服务。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Server {
    /// id。
    pub id: String,
    /// 展示名。
    pub label: String,
    /// 传输方式与对应配置。
    pub transport: ServerTransport,
}

impl Server {
    /// 返回 HTTP 传输的端点地址；stdio 服务返回 `None`。
    pub fn url(&self) -> Option<&str> {
        match &self.transport {
            ServerTransport::Http { url, .. } => Some(url.as_str()),
            ServerTransport::Stdio { .. } => None,
        }
    }

    /// 返回启用中的 OAuth 2.1 运行时精简配置；未启用或 stdio 服务返回 `None`。
    pub fn oauth_config(&self) -> Option<&oauth::OAuthRuntimeConfig> {
        match &self.transport {
            ServerTransport::Http { oauth, .. } => oauth.as_ref(),
            ServerTransport::Stdio { .. } => None,
        }
    }

    /// 归一化后的全部 HTTP 鉴权请求头（同时兼容 `auth_headers` 与旧版 `auth_pool`，按小写头名去重且首项生效）。
    /// stdio 服务返回空列表。
    pub fn resolved_auth_headers(&self) -> Vec<AuthHeader> {
        let ServerTransport::Http {
            auth_pool,
            auth_headers,
            ..
        } = &self.transport
        else {
            return Vec::new();
        };
        normalize_auth_headers(auth_headers, auth_pool.as_deref())
    }

    /// 归一化后的全部 stdio 环境变量 KeyPool 引用（保留首次声明的大小写，按大小写不敏感去重以兼容 Windows）。
    /// HTTP 服务返回空列表。
    pub fn resolved_env(&self) -> Vec<EnvVar> {
        let ServerTransport::Stdio { env, .. } = &self.transport else {
            return Vec::new();
        };
        normalize_env_vars(env)
    }

    /// 设置页「地址」列展示文案：HTTP 展示 `url`，stdio 展示 `command + args`，绝不暴露 `env` 密钥或池名。
    pub fn display_address(&self) -> String {
        match &self.transport {
            ServerTransport::Http { url, .. } => url.clone(),
            ServerTransport::Stdio { command, args, .. } => format_stdio_command(command, args),
        }
    }
}

/// 校验环境变量名：与宿主 `mcp_stdio` 及网关配置一致（`[A-Za-z_][A-Za-z0-9_]*`，最长 128 字节）。
pub(crate) fn is_valid_env_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    name.len() <= 128
        && bytes
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

pub(crate) fn normalize_auth_headers(
    headers: &[AuthHeader],
    auth_pool: Option<&str>,
) -> Vec<AuthHeader> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for h in headers {
        let name = h.name.trim().to_ascii_lowercase();
        let pool = h.pool.trim();
        if name.is_empty() || pool.is_empty() || !seen.insert(name.clone()) {
            continue;
        }
        out.push(AuthHeader {
            name,
            pool: pool.to_string(),
            bearer: h.bearer,
        });
    }
    if let Some(pool) = auth_pool.map(str::trim).filter(|p| !p.is_empty())
        && seen.insert("authorization".to_string())
    {
        out.push(AuthHeader {
            name: "authorization".to_string(),
            pool: pool.to_string(),
            bearer: true,
        });
    }
    out
}

pub(crate) fn normalize_env_vars(items: &[EnvVar]) -> Vec<EnvVar> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for item in items {
        let name = item.name.trim();
        let pool = item.pool.trim();
        if !is_valid_env_name(name) || pool.is_empty() || !seen.insert(name.to_ascii_lowercase()) {
            continue;
        }
        out.push(EnvVar {
            name: name.to_string(),
            pool: pool.to_string(),
        });
    }
    out
}

fn format_cli_token(token: &str) -> String {
    if !token.is_empty() && !token.chars().any(char::is_whitespace) {
        token.to_string()
    } else {
        let escaped = token.replace('\\', "\\\\").replace('"', "\\\"");
        cat3("\"", &escaped, "\"")
    }
}

fn format_stdio_command(command: &str, args: &[String]) -> String {
    let mut parts = Vec::with_capacity(1 + args.len());
    parts.push(format_cli_token(command));
    for arg in args {
        parts.push(format_cli_token(arg));
    }
    parts.join(" ")
}

/// 构造 MCP `initialize` JSON-RPC 请求（HTTP 与 stdio 统一复用）。
pub fn initialize_request() -> Value {
    let mut req = parse_static_json(
        r#"{"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"","capabilities":{},"clientInfo":{"name":"zenpie-mcp-hub","version":""}}}"#,
    );
    req["params"]["protocolVersion"] = Value::String(MCP_PROTOCOL_VERSION.to_owned());
    req["params"]["clientInfo"]["version"] = Value::String(PLUGIN_VERSION.to_owned());
    req
}

/// 构造 MCP `notifications/initialized` 通知（HTTP 与 stdio 统一复用）。
pub fn initialized_notification() -> Value {
    jobj!("jsonrpc": "2.0", "method": "notifications/initialized")
}

pub fn build_stdio_request(
    command: &str,
    args: &[String],
    env: Map<String, Value>,
    method: &str,
    params: Value,
    timeout_ms: Option<u64>,
) -> Value {
    let steps = vec![
        jobj!("write": initialize_request(), "expect_id": 0),
        jobj!("write": initialized_notification()),
        jobj!(
            "write": jobj!(
                "jsonrpc": "2.0",
                "id": 1,
                "method": method,
                "params": params,
            ),
            "expect_id": 1,
        ),
    ];
    let mut req = jobj!(
        "command": command,
        "args": args.iter().cloned().map(Value::String).collect::<Vec<_>>(),
        "env": Value::Object(env),
        "init_steps": 2u64,
        "steps": steps,
    );
    if let Some(ms) = timeout_ms {
        req["timeout_ms"] = Value::from(ms);
    }
    req
}

/// 解析宿主 `host::mcp_stdio_call` 返回的 `{"responses": [init_resp, call_resp]}`（纯函数）。
pub fn parse_stdio_rpc_responses(server_id: &str, payload: &Value) -> Result<Value, String> {
    let responses = payload
        .get("responses")
        .and_then(Value::as_array)
        .filter(|list| list.len() >= 2)
        .ok_or_else(|| cat2(server_id, ": stdio 桥接响应缺少完整结果"))?;
    if let Some(msg) = rpc_error_message(&responses[0]) {
        return Err(cat4(server_id, " initialize: ", &msg, ""));
    }
    if let Some(msg) = rpc_error_message(&responses[1]) {
        return Err(cat3(server_id, ": ", &msg));
    }
    Ok(responses[1].get("result").cloned().unwrap_or(Value::Null))
}

pub(crate) fn parse_auth_headers(s: &Value) -> Vec<AuthHeader> {
    let raw: Vec<AuthHeader> = s
        .get("auth_headers")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|item| {
                    let name = item.get("name").and_then(Value::as_str)?.to_string();
                    let pool = item.get("pool").and_then(Value::as_str)?.to_string();
                    Some(AuthHeader {
                        name,
                        pool,
                        bearer: item.get("bearer").and_then(Value::as_bool).unwrap_or(false),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    normalize_auth_headers(&raw, None)
}

pub(crate) fn parse_env_vars(s: &Value) -> Vec<EnvVar> {
    let raw: Vec<EnvVar> = s
        .get("env")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|item| {
                    let name = item.get("name").and_then(Value::as_str)?.to_string();
                    let pool = item.get("pool").and_then(Value::as_str)?.to_string();
                    Some(EnvVar { name, pool })
                })
                .collect()
        })
        .unwrap_or_default();
    normalize_env_vars(&raw)
}

fn parse_stdio_args(s: &Value) -> Option<Vec<String>> {
    match s.get("args") {
        None | Some(Value::Null) => Some(Vec::new()),
        Some(Value::Array(list)) => {
            let mut out = Vec::with_capacity(list.len());
            for item in list {
                let arg = item.as_str()?;
                if arg.contains('\0') {
                    return None;
                }
                out.push(arg.to_string());
            }
            Some(out)
        }
        Some(_) => None,
    }
}

/// 对等节点分配记录 id 的前缀。
pub const PEER_PREFIX: &str = "peer:";
/// `Slot::Tools` 插件反射工具分配记录 id 的前缀。
pub const TOOL_PREFIX: &str = "tool:";

/// 对等节点在三维矩阵里的分配 id（`peer:<peer_id>`）。
pub fn peer_assignment_id(peer: &str) -> String {
    cat2(PEER_PREFIX, peer)
}

/// `Slot::Tools` 插件整组分配 id（`tool:<plugin_id>`）。
pub fn plugin_assignment_id(plugin_id: &str) -> String {
    cat2(TOOL_PREFIX, plugin_id)
}

/// `Slot::Tools` 单个工具分配 / 目录条目 id（`tool:<plugin_id>::<tool>`）。
pub fn plugin_tool_id(plugin_id: &str, tool: &str) -> String {
    cat4(TOOL_PREFIX, plugin_id, "::", tool)
}

/// 全部上游 MCP 服务（纯函数，支持 Streamable HTTP 与 stdio）。
/// 占用 `peer:` / `tool:` 保留前缀、重复 `id` 或字段非法的条目被忽略。
pub fn servers(settings: &Value) -> Vec<Server> {
    let Some(list) = settings.get("servers").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut seen_ids = BTreeSet::new();
    let mut out = Vec::with_capacity(list.len());
    for s in list {
        let Some(id) = s
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
        else {
            continue;
        };
        if id.starts_with(PEER_PREFIX) || id.starts_with(TOOL_PREFIX) {
            continue;
        }
        let url = s
            .get("url")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|u| !u.is_empty());
        let command = s
            .get("command")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|c| !c.is_empty() && !c.chars().any(char::is_control));
        let transport = match (url, command) {
            (Some(url), None) => ServerTransport::Http {
                url: url.to_string(),
                auth_pool: s
                    .get("auth_pool")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|p| !p.is_empty())
                    .map(str::to_string),
                auth_headers: parse_auth_headers(s),
                oauth: oauth::parse_oauth_runtime(s),
            },
            (None, Some(command)) => {
                let Some(args) = parse_stdio_args(s) else {
                    continue;
                };
                ServerTransport::Stdio {
                    command: command.to_string(),
                    args,
                    env: parse_env_vars(s),
                    timeout_ms: s
                        .get("timeout_ms")
                        .and_then(Value::as_u64)
                        .filter(|&ms| ms > 0),
                }
            }
            _ => continue,
        };
        if !seen_ids.insert(id.to_string()) {
            continue;
        }
        let label = s
            .get("label")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .unwrap_or(id)
            .to_string();
        out.push(Server {
            id: id.to_string(),
            label,
            transport,
        });
    }
    out
}

fn find_assignment_in(list: &[Assignment], server: &str) -> Assignment {
    list.iter()
        .find(|a| a.id == server)
        .cloned()
        .unwrap_or(Assignment {
            id: server.to_string(),
            label: server.to_string(),
            enabled: true,
            targets: Targets::Global,
            load_mode: LoadMode::Static,
        })
}

/// 某个远程服务的分配；未配置时为「全局默认、静态常驻」。
pub fn assignment(settings: &Value, server: &str) -> Assignment {
    let list = assignments_of(settings);
    find_assignment_in(&list, server)
}

/// 对某个 Agent 可见的远程 MCP 服务及其加载模式。
pub fn visible_servers(settings: &Value, agent: Option<&str>) -> Vec<(Server, LoadMode)> {
    let list = assignments_of(settings);
    servers(settings)
        .into_iter()
        .filter_map(|s| {
            let a = find_assignment_in(&list, &s.id);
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
    /// 可选检索关键词（供 `zenpie_find_tools` 渐进式检索匹配中英文词）。
    pub keywords: Vec<String>,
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
                    let keywords = item
                        .get("keywords")
                        .and_then(Value::as_array)
                        .map(|ks| {
                            ks.iter()
                                .filter_map(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default();
                    Some(ReflectedPluginTool {
                        plugin_id,
                        tool_id,
                        name,
                        title,
                        description,
                        input_schema,
                        annotations,
                        category,
                        keywords,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn find_plugin_tool_assignment_in(list: &[Assignment], plugin_id: &str, name: &str) -> Assignment {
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

/// 查询某条 `Slot::Tools` 反射工具的分配记录；未配置时默认关闭（`enabled: false`）。
///
/// 匹配优先级：
/// 1. 精确单工具分配 `tool:<plugin_id>::<name>`；
/// 2. 整插件分配 `tool:<plugin_id>`；
/// 3. 裸工具名 `<name>`。
pub fn plugin_tool_assignment(settings: &Value, plugin_id: &str, name: &str) -> Assignment {
    let list = assignments_of(settings);
    find_plugin_tool_assignment_in(&list, plugin_id, name)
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
    plugin_tool_entries_with_schemas(settings, agent, tools, false)
}

pub fn plugin_tool_entries_with_schemas(
    settings: &Value,
    agent: Option<&str>,
    tools: &[ReflectedPluginTool],
    include_dynamic_schemas: bool,
) -> Vec<Value> {
    let list = assignments_of(settings);
    let visible: Vec<(&ReflectedPluginTool, LoadMode)> = tools
        .iter()
        .filter_map(|t| {
            let a = find_plugin_tool_assignment_in(&list, &t.plugin_id, &t.name);
            a.visible_to(agent).then_some((t, a.load_mode))
        })
        .collect();
    let local_prefixes: Vec<String> = servers(settings)
        .iter()
        .map(|s| cat2(&s.id, "__"))
        .collect();
    let mut counts: Vec<(&str, usize)> = Vec::new();
    for (t, _) in &visible {
        if let Some((_, n)) = counts.iter_mut().find(|(k, _)| *k == t.name.as_str()) {
            *n += 1;
        } else {
            counts.push((t.name.as_str(), 1));
        }
    }
    let mut seen_ids: Vec<&str> = Vec::with_capacity(visible.len());
    let mut out = Vec::with_capacity(visible.len());
    for (t, mode) in visible {
        if seen_ids.contains(&t.tool_id.as_str()) {
            continue;
        }
        seen_ids.push(t.tool_id.as_str());
        let clash = local_prefixes
            .iter()
            .any(|pre| t.name.starts_with(pre.as_str()))
            || counts
                .iter()
                .find(|(k, _)| *k == t.name.as_str())
                .is_some_and(|(_, n)| *n > 1);
        let exposed = if clash {
            tool_name(&t.plugin_id, &t.name)
        } else {
            sanitize_tool_segment(&t.name)
        };
        let mut e = jobj!(
            "id": t.tool_id.as_str(),
            "name": exposed,
            "description": t.description.as_str(),
            "load_mode": mode.as_str(),
            "plugin_tool": jobj!("plugin_id": t.plugin_id.as_str(), "tool": t.name.as_str()),
        );
        if let Some(title) = &t.title {
            e["title"] = Value::String(title.clone());
        }
        if let Some(category) = &t.category {
            e["category"] = Value::String(category.clone());
        }
        if !t.keywords.is_empty() {
            e["keywords"] = strs_to_json(&t.keywords);
        }
        if let Some(annotations) = &t.annotations {
            e["annotations"] = annotations.clone();
        }
        if mode == LoadMode::Static || include_dynamic_schemas {
            e["input_schema"] = t
                .input_schema
                .clone()
                .unwrap_or_else(|| jobj!("type": "object"));
        }
        out.push(e);
    }
    out
}

fn find_peer_assignment_in(list: &[Assignment], peer: &str) -> Assignment {
    let id = peer_assignment_id(peer);
    list.iter()
        .find(|a| a.id == id)
        .cloned()
        .unwrap_or(Assignment {
            label: peer.to_string(),
            id,
            enabled: false,
            targets: Targets::Global,
            load_mode: LoadMode::Static,
        })
}

/// 某个对等节点的分配；未配置时默认不可见（需在矩阵里显式开启并勾选 Agent）。
pub fn peer_assignment(settings: &Value, peer: &str) -> Assignment {
    let list = assignments_of(settings);
    find_peer_assignment_in(&list, peer)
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
    peer_entries_with_schemas(settings, agent, peers, reserved_names, false)
}

pub fn peer_entries_with_schemas(
    settings: &Value,
    agent: Option<&str>,
    peers: &[PeerTools],
    reserved_names: &BTreeSet<String>,
    include_dynamic_schemas: bool,
) -> Vec<Value> {
    let list = assignments_of(settings);
    let visible: Vec<(&PeerTools, LoadMode)> = peers
        .iter()
        .filter_map(|p| {
            let a = find_peer_assignment_in(&list, &p.id);
            a.visible_to(agent).then_some((p, a.load_mode))
        })
        .collect();
    let local_prefixes: Vec<String> = servers(settings)
        .iter()
        .map(|s| cat2(&s.id, "__"))
        .collect();
    let mut counts: Vec<(&str, usize)> = Vec::new();
    for (p, _) in &visible {
        for t in &p.tools {
            let name = str_of(t, "name");
            if let Some((_, n)) = counts.iter_mut().find(|(k, _)| *k == name) {
                *n += 1;
            } else {
                counts.push((name, 1));
            }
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
                || counts
                    .iter()
                    .find(|(k, _)| *k == native)
                    .is_some_and(|(_, n)| *n > 1);
            let name = if clash {
                tool_name(&p.id, native)
            } else {
                sanitize_tool_segment(native)
            };
            let mut e = jobj!(
                "id": cat3(&peer_assignment_id(&p.id), "::", native),
                "name": name,
                "description": cat4("[", &p.label, "] ", str_of(t, "description")),
                "load_mode": mode.as_str(),
                "peer": jobj!("id": p.id.as_str(), "tool": native),
            );
            if mode == LoadMode::Static || include_dynamic_schemas {
                e["input_schema"] = t
                    .get("input_schema")
                    .filter(|v| !v.is_null())
                    .cloned()
                    .unwrap_or_else(|| jobj!("type": "object"));
            }
            out.push(e);
        }
    }
    out
}

fn sanitize_tool_segment(raw: &str) -> String {
    let sanitized: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if sanitized.len() <= 64 {
        return sanitized;
    }
    let h = zenpie_plugins_kit::fnv1a_64(raw.as_bytes());
    let folded = ((h >> 32) ^ h) as u32;
    let mut out = String::with_capacity(64);
    out.push_str(&sanitized[..55]);
    out.push('_');
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for shift in (0..8).rev() {
        out.push(HEX[((folded >> (shift * 4)) & 0x0f) as usize] as char);
    }
    out
}

pub fn tool_name(server: &str, tool: &str) -> String {
    sanitize_tool_segment(&cat3(server, "__", tool))
}

pub fn split_id(id: &str) -> Option<(&str, &str)> {
    id.split_once("::")
}

fn is_rpc_response(v: &Value) -> bool {
    v.is_object() && (v.get("result").is_some() || v.get("error").is_some_and(|e| !e.is_null()))
}

fn pick_rpc_message(v: Value, expected_id: Option<&Value>) -> Option<Value> {
    match v {
        Value::Object(_) => {
            if let Some(eid) = expected_id {
                if v.get("id") == Some(eid) || (v.get("id").is_none() && is_rpc_response(&v)) {
                    Some(v)
                } else {
                    None
                }
            } else if is_rpc_response(&v) || v.get("jsonrpc").is_some() {
                Some(v)
            } else {
                None
            }
        }
        Value::Array(items) => {
            if let Some(eid) = expected_id {
                items
                    .into_iter()
                    .find(|item| item.is_object() && item.get("id") == Some(eid))
            } else {
                items.into_iter().find(is_rpc_response)
            }
        }
        _ => None,
    }
}

pub fn parse_rpc_body_for_id(raw: &[u8], expected_id: Option<&Value>) -> Option<Value> {
    if let Ok(v) = serde_json::from_slice::<Value>(raw)
        && let Some(found) = pick_rpc_message(v, expected_id)
    {
        return Some(found);
    }
    let text = String::from_utf8_lossy(raw);
    let mut data_lines: Vec<&str> = Vec::new();
    let mut fallback: Option<Value> = None;
    let flush = |lines: &mut Vec<&str>, fallback: &mut Option<Value>| -> Option<Value> {
        if lines.is_empty() {
            return None;
        }
        let payload = lines.join("\n");
        lines.clear();
        let trimmed = payload.trim();
        if trimmed.is_empty() {
            return None;
        }
        let val = serde_json::from_str::<Value>(trimmed).ok()?;
        if let Some(exact) = pick_rpc_message(val.clone(), expected_id) {
            return Some(exact);
        }
        if fallback.is_none() {
            *fallback = pick_rpc_message(val, None);
        }
        None
    };
    for line in text.lines() {
        let stripped = line.strip_suffix('\r').unwrap_or(line);
        if stripped.is_empty() {
            if let Some(found) = flush(&mut data_lines, &mut fallback) {
                return Some(found);
            }
            continue;
        }
        if let Some(rest) = stripped.strip_prefix("data:") {
            data_lines.push(rest.strip_prefix(' ').unwrap_or(rest));
        }
    }
    flush(&mut data_lines, &mut fallback).or(fallback)
}

pub fn parse_rpc_body(raw: &[u8]) -> Option<Value> {
    parse_rpc_body_for_id(raw, None)
}

pub fn rpc_error_message(resp: &Value) -> Option<String> {
    let err = resp.get("error").filter(|e| !e.is_null())?;
    let msg = str_of(err, "message").trim();
    Some(if msg.is_empty() {
        "未知 JSON-RPC 错误".to_string()
    } else {
        msg.to_string()
    })
}

pub fn should_report_keypool_error(code: &str) -> bool {
    !matches!(code, "capability-denied" | "unsupported" | "invalid-input")
}

pub fn tool_input_schema(tool: &Value) -> Value {
    tool.get("inputSchema")
        .or_else(|| tool.get("input_schema"))
        .filter(|v| v.is_object())
        .cloned()
        .unwrap_or_else(|| jobj!("type": "object"))
}

pub fn entry(server: &Server, mode: LoadMode, tool: &Value) -> Value {
    entry_with_schema(server, mode, tool, mode == LoadMode::Static)
}

pub fn entry_with_schema(
    server: &Server,
    mode: LoadMode,
    tool: &Value,
    include_schema: bool,
) -> Value {
    let name = str_of(tool, "name");
    let mut e = jobj!(
        "id": cat3(&server.id, "::", name),
        "name": tool_name(&server.id, name),
        "description": cat4("[", &server.label, "] ", str_of(tool, "description")),
        "load_mode": mode.as_str(),
    );
    let title = str_of(tool, "title").trim();
    if !title.is_empty() {
        e["title"] = Value::String(title.to_string());
    }
    if let Some(ann) = tool.get("annotations").filter(|v| v.is_object()) {
        e["annotations"] = ann.clone();
    }
    if include_schema {
        e["input_schema"] = tool_input_schema(tool);
    }
    e
}

/// 从上游 `tools/list` JSON-RPC 响应构造连通性测试结果（含 `tool_count` 与 `tools` 接口摘要列表）。
pub fn test_server_result(rpc_result: &Value) -> Value {
    let mut tools = Vec::new();
    let arr = rpc_result
        .get("tools")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    for t in arr {
        let name = str_of(t, "name").trim();
        if name.is_empty() {
            continue;
        }
        let desc = str_of(t, "description").trim();
        let title = str_of(t, "title").trim();
        let mut item = jobj!("name": name, "description": desc);
        if !title.is_empty() && title != name {
            item["title"] = Value::String(title.into());
        }
        tools.push(item);
    }
    jobj!("tool_count": arr.len(), "tools": tools)
}

/// 统一分发无宿主网络/存储 I/O 的 `ui-decl#invoke-action` 纯逻辑动作（供 Wasm 与原生单测共用）。
pub fn invoke_pure_action(
    action: &str,
    input: &Value,
) -> Option<Result<Value, zenpie_plugin::PluginError>> {
    use zenpie_plugin::PluginError;
    match action {
        "registry-capabilities" => Some(Ok(registry::capabilities_json())),
        "mcp-curated-meta" => Some(Ok(registry::curated_meta_action(input))),
        "parse_mcp_import" => {
            Some(import::parse_mcp_import(input).map_err(PluginError::invalid_input))
        }
        "prepare_mcp_server" => {
            Some(import::prepare_mcp_server(input).map_err(PluginError::invalid_input))
        }
        "mcp-progressive-meta" => Some(Ok(progressive::progressive_meta_action(input))),
        "mcp-progressive-find" => Some(Ok(progressive::progressive_find_action(input))),
        "mcp-progressive-resolve" => Some(Ok(progressive::progressive_resolve_action(input))),
        "mcp-tool-groups-normalize" => Some(Ok(progressive::tool_groups_normalize_action(input))),
        "mcp-server-check-duplicate" => Some(Ok(servers_crud::check_duplicate_action(input))),
        "mcp-server-list-normalized" => Some(Ok(servers_crud::list_normalized_action(input))),
        "mcp-server-prepare-upsert" => {
            Some(servers_crud::prepare_upsert_action(input).map_err(PluginError::invalid_input))
        }
        "mcp-server-prepare-delete" => {
            Some(servers_crud::prepare_delete_action(input).map_err(PluginError::invalid_input))
        }
        "mcp-oauth-prepare-logout" => {
            Some(oauth::prepare_logout_action(input).map_err(PluginError::invalid_input))
        }
        _ => None,
    }
}

zenpie_plugin::abi_section!("mcp-hub-plugin");
zenpie_plugin::export!("mcp-hub", "discover-catalog", discover_catalog);
zenpie_plugin::export!("mcp-hub", "load-tool-schema", load_tool_schema);
zenpie_plugin::export!("mcp-hub", "call-tool", call_tool);
zenpie_plugin::export!("ui-decl", "describe", ui_describe);
zenpie_plugin::export!("ui-decl", "render-view", ui_describe);
zenpie_plugin::export!("ui-decl", "invoke-action", invoke_action);

#[cfg(target_arch = "wasm32")]
mod wasm;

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
