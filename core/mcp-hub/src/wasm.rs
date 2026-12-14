//! `mcp-hub` Wasm 端运行时实现（`wasm32-unknown-unknown`）：HTTP / stdio 上游 RPC 与 WIT 导出。

use std::collections::BTreeSet;

use serde_json::{Map, Value};
use zenpie_decl::LoadMode;
use zenpie_plugin::guest::host;
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::wasm::{http, settings};
use zenpie_plugins_kit::{
    action_call, fnv1a_64, header, header_value, key_outcome, retry_after_ms, str_of,
};

use crate::{
    EnvVar, PEER_PREFIX, Server, ServerTransport, TOOL_PREFIX, build_stdio_request, cat2, cat3,
    describe, entry, initialize_request, initialized_notification, invoke_pure_action, parse_peers,
    parse_plugin_tools, parse_rpc_body, parse_stdio_rpc_responses, peer_entries,
    plugin_tool_entries, registry, rpc_error_message, servers, should_report_keypool_error,
    split_id, test_server_result, tool_input_schema, visible_servers,
};

/// 一次 JSON-RPC 往返（HTTP 与 stdio 均由本插件完成 initialize 握手与响应解析）。
fn rpc(server: &Server, method: &str, params: Value) -> Result<Value, PluginError> {
    match &server.transport {
        ServerTransport::Http { url, .. } => rpc_http(server, url, method, params),
        ServerTransport::Stdio {
            command,
            args,
            timeout_ms,
            ..
        } => rpc_stdio(
            &server.id,
            command,
            args,
            server.resolved_env(),
            method,
            params,
            *timeout_ms,
        ),
    }
}

fn rpc_stdio(
    server_id: &str,
    command: &str,
    args: &[String],
    env_vars: Vec<EnvVar>,
    method: &str,
    params: Value,
    timeout_ms: Option<u64>,
) -> Result<Value, PluginError> {
    let mut env = Map::with_capacity(env_vars.len());
    let mut leases: Vec<(String, String)> = Vec::with_capacity(env_vars.len());
    for var in env_vars {
        let (key_id, secret) = host::keypool_acquire(&var.pool)?;
        env.insert(var.name, Value::String(secret));
        leases.push((var.pool, key_id));
    }
    let req = build_stdio_request(command, args, env, method, params, timeout_ms);
    let raw = host::mcp_stdio_call(&req);
    let res =
        raw.and_then(|v| parse_stdio_rpc_responses(server_id, &v).map_err(PluginError::internal));
    let outcome = match &res {
        Ok(_) => Some("ok"),
        Err(e) if should_report_keypool_error(&e.code) => Some("transient-error"),
        Err(_) => None,
    };
    if let Some(outcome) = outcome {
        for (pool, key_id) in &leases {
            host::keypool_report(pool, key_id, outcome, None);
        }
    }
    res
}

fn http_status_error(server_id: &str, stage: &str, status: u16) -> PluginError {
    let code = match status {
        401 | 403 => "unauthorized",
        _ => "internal",
    };
    PluginError::new(
        code,
        crate::cat5(
            server_id,
            " ",
            stage,
            " 返回 ",
            &crate::u_str(status as usize),
        ),
    )
}

fn session_cache_key(server_id: &str, url: &str) -> String {
    let h = fnv1a_64(cat3(server_id, "\n", url).as_bytes());
    format!("mem.mcp.sess.{h:016x}")
}

fn load_cached_session(key: &str) -> Option<String> {
    let raw = host::storage_read(key).ok().flatten()?;
    let sid = String::from_utf8(raw).ok()?;
    let trimmed = sid.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn save_cached_session(key: &str, sid: &str) {
    let _ = host::storage_write(key, sid.as_bytes());
}

fn clear_cached_session(key: &str) {
    let _ = host::storage_delete(key);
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
            cat2("Bearer ", &secret)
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
    let sess_key = session_cache_key(&server.id, url);
    let rpc_body = jobj!("jsonrpc": "2.0", "id": 1, "method": method, "params": params);

    // 优先复用易失内存中已握手的 mcp-session-id（单次 RTT）；会话失效（400/404/410）时自动清缓存并重握手
    if let Some(cached_sid) = load_cached_session(&sess_key) {
        let mut headers = base.clone();
        headers.push(header("mcp-session-id", &cached_sid));
        match send(headers, rpc_body.clone()) {
            Ok((status, resp_h, raw)) if status < 400 => {
                if let Some(new_sid) = header_value(&resp_h, "mcp-session-id")
                    && new_sid != cached_sid
                {
                    save_cached_session(&sess_key, &new_sid);
                }
                report_leases(status, &resp_h);
                let v = parse_rpc_body(&raw)
                    .ok_or_else(|| PluginError::internal("上游响应不是 JSON-RPC"))?;
                if let Some(msg) = rpc_error_message(&v) {
                    return Err(PluginError::internal(cat3(&server.id, ": ", &msg)));
                }
                return Ok(v.get("result").cloned().unwrap_or(Value::Null));
            }
            Ok((400 | 404 | 410, _, _)) => {
                clear_cached_session(&sess_key);
            }
            Ok((status, resp_h, _)) => {
                report_leases(status, &resp_h);
                return Err(http_status_error(&server.id, method, status));
            }
            Err(e) => {
                if should_report_keypool_error(&e.code) {
                    report_leases(503, &Value::Null);
                }
                return Err(e);
            }
        }
    }

    let init = initialize_request();
    let (status, h, init_raw) = match send(base.clone(), init) {
        Ok(resp) => resp,
        Err(e) => {
            if should_report_keypool_error(&e.code) {
                report_leases(503, &Value::Null);
            }
            return Err(e);
        }
    };
    if status >= 400 {
        report_leases(status, &h);
        return Err(http_status_error(&server.id, "initialize", status));
    }
    if let Some(init_body) = parse_rpc_body(&init_raw)
        && let Some(msg) = rpc_error_message(&init_body)
    {
        report_leases(502, &h);
        return Err(PluginError::internal(cat3(
            &server.id,
            " initialize: ",
            &msg,
        )));
    }
    let mut headers = base;
    if let Some(sid) = header_value(&h, "mcp-session-id") {
        save_cached_session(&sess_key, &sid);
        headers.push(header("mcp-session-id", &sid));
    }
    let _ = send(headers.clone(), initialized_notification());
    let (status, resp_h, raw) = match send(headers, rpc_body) {
        Ok(resp) => resp,
        Err(e) => {
            if should_report_keypool_error(&e.code) {
                report_leases(503, &Value::Null);
            }
            return Err(e);
        }
    };
    report_leases(status, &resp_h);
    if status >= 400 {
        return Err(http_status_error(&server.id, method, status));
    }
    let v = parse_rpc_body(&raw).ok_or_else(|| PluginError::internal("上游响应不是 JSON-RPC"))?;
    if let Some(msg) = rpc_error_message(&v) {
        return Err(PluginError::internal(cat3(&server.id, ": ", &msg)));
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
            out.push(jobj!(
                "id": cat2(&server.id, "::*"),
                "name": server.id.as_str(),
                "description": server.label.as_str(),
                "load_mode": mode.as_str(),
                "placeholder": true,
            ));
            continue;
        }
        match rpc(&server, "tools/list", Value::Object(Map::new())) {
            Ok(r) => {
                for t in r
                    .get("tools")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default()
                {
                    if str_of(&t, "name").trim().is_empty() {
                        continue;
                    }
                    out.push(entry(&server, mode, &t));
                }
            }
            // 单个上游故障不影响其它服务
            Err(e) => host::log(3, &cat3(&server.id, " 不可用：", &e.message)),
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
        let r = rpc(&server, "tools/list", Value::Object(Map::new()))?;
        r.get("tools")
            .and_then(Value::as_array)
            .and_then(|a| a.iter().find(|t| str_of(t, "name") == tool))
            .map(tool_input_schema)
            .ok_or_else(|| PluginError::invalid_input(cat3("工具 ", &tool, " 不存在")))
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
        let tool_args = args
            .get("args")
            .filter(|v| !v.is_null())
            .cloned()
            .unwrap_or_else(|| Value::Object(Map::new()));
        rpc(
            &server,
            "tools/call",
            jobj!("name": tool, "arguments": tool_args),
        )
    })())
}

pub fn ui_describe(_: Value) -> Option<Value> {
    result(Ok(describe(&settings("default"))))
}

pub fn invoke_action(args: Value) -> Option<Value> {
    let (call, action) = action_call(&args);
    let input = call
        .get("input")
        .or_else(|| call.get("inputs"))
        .filter(|v| v.is_object())
        .unwrap_or(call);
    if let Some(res) = invoke_pure_action(action, input) {
        return result(res);
    }
    match action {
        "registry-sources" => result(registry::wasm::sources_info()),
        "registry-search" => result(registry::wasm::search(call)),
        "registry-preview" => result(registry::wasm::preview(call)),
        "test-server" | "test_server" => {
            let server_id = str_of(call, "server_id");
            let s = settings("default");
            let Some(server) = servers(&s).into_iter().find(|sv| sv.id == server_id) else {
                return result(Err(PluginError::invalid_input(cat3(
                    "未知 MCP 服务 `",
                    server_id,
                    "`",
                ))));
            };
            result(
                rpc(&server, "tools/list", Value::Object(Map::new()))
                    .map(|r| test_server_result(&r)),
            )
        }
        _ => result(Err(PluginError::unsupported(cat3(
            "mcp-hub 不支持界面动作 `",
            action,
            "`",
        )))),
    }
}
