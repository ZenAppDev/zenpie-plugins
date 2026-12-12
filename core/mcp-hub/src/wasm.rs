//! `mcp-hub` Wasm 端运行时实现（`wasm32-unknown-unknown`）：HTTP / stdio 上游 RPC 与 WIT 导出。

use std::collections::BTreeSet;

use serde_json::{Map, Value, json};
use zenpie_decl::LoadMode;
use zenpie_plugin::guest::host;
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::wasm::{http, settings};
use zenpie_plugins_kit::{header, header_value, key_outcome, retry_after_ms, str_of};

use crate::{
    EnvVar, PEER_PREFIX, Server, ServerTransport, TOOL_PREFIX, build_stdio_request, describe,
    entry, parse_peers, parse_plugin_tools, parse_rpc_body, peer_entries, plugin_tool_entries,
    registry, servers, split_id, visible_servers,
};

/// 一次 JSON-RPC 往返（HTTP 含 initialize 会话；stdio 由宿主完成握手与生命周期管理）。
fn rpc(server: &Server, method: &str, params: Value) -> Result<Value, PluginError> {
    match &server.transport {
        ServerTransport::Http { url, .. } => rpc_http(server, url, method, params),
        ServerTransport::Stdio { command, args, .. } => {
            rpc_stdio(command, args, server.resolved_env(), method, params)
        }
    }
}

fn rpc_stdio(
    command: &str,
    args: &[String],
    env_vars: Vec<EnvVar>,
    method: &str,
    params: Value,
) -> Result<Value, PluginError> {
    let mut env = Map::with_capacity(env_vars.len());
    let mut leases: Vec<(String, String)> = Vec::with_capacity(env_vars.len());
    for var in env_vars {
        let (key_id, secret) = host::keypool_acquire(&var.pool)?;
        env.insert(var.name, Value::String(secret));
        leases.push((var.pool, key_id));
    }
    let req = build_stdio_request(command, args, env, method, params);
    let res = host::mcp_stdio_call(&req);
    let outcome = if res.is_ok() { "ok" } else { "transient-error" };
    for (pool, key_id) in &leases {
        host::keypool_report(pool, key_id, outcome, None);
    }
    res
}

fn rpc_http(server: &Server, url: &str, method: &str, params: Value) -> Result<Value, PluginError> {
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
    let send = |headers: Vec<Value>, body: Value| -> Result<(u16, Value, Vec<u8>), PluginError> {
        http(
            "POST",
            url,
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
    let v = parse_rpc_body(&raw).ok_or_else(|| PluginError::internal("上游响应不是 JSON-RPC"))?;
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
    PluginError::unsupported("插件工具由主程序直接路由到对应 Slot::Tools 插件，工具中心不单独直连")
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
