//! 工具只依赖回环 HTTP 和宿主密钥池。失败时不自动重试有副作用的调用。
use crate::{
    MAX_REPLY, MAX_REQUEST, POOL, describe_ui, descriptor, http_token, port, session_id, validate,
};
use serde_json::{Value, json};
use zenpie_plugin::{PluginError, guest::host, result};
use zenpie_plugins_kit::{
    action_call, header, key_outcome, mcp_error_result, str_of,
    wasm::{http_bounded, settings},
};

pub fn discover_tools(_: Value) -> Option<Value> {
    result(descriptor("browser").map(|tool| json!({"tools": [tool]})))
}

pub fn load_tool_schema(args: Value) -> Option<Value> {
    result(descriptor(str_of(&args, "tool")))
}

pub fn ui_describe(_: Value) -> Option<Value> {
    result(serde_json::to_value(describe_ui()).map_err(|e| PluginError::internal(e.to_string())))
}

pub fn call_tool(args: Value) -> Option<Value> {
    if args["tool"] != "browser" {
        return result(Err(PluginError::invalid_input("未知浏览器工具")));
    }
    let call = &args["arguments"];
    if let Err(e) = validate(call) {
        return result(Ok(mcp_error_result(format!("BAD_ARGS: {e}"))));
    }
    result(Ok(send(call, &args["ctx"])))
}

pub fn invoke_action(args: Value) -> Option<Value> {
    let (_, action) = action_call(&args);
    if action != "test-connection" {
        return result(Err(PluginError::unsupported("未知界面动作")));
    }
    let res = send(&json!({"action":"browsers"}), &Value::Null);
    result(Ok(
        json!({"ok":res["isError"] != true, "message": res["content"][0]["text"]}),
    ))
}

fn send(args: &Value, ctx: &Value) -> Value {
    let port = match port(&settings("default")) {
        Ok(p) => p,
        Err(e) => return mcp_error_result(e),
    };
    let body = serde_json::to_vec(&json!({"session": session_id(ctx, args), "args": args}))
        .unwrap_or_default();
    if body.len() > MAX_REQUEST {
        return mcp_error_result("调用参数超过 512 KiB，请缩短脚本或文本");
    }
    let Ok((id, key)) = host::keypool_acquire(POOL) else {
        return mcp_error_result("请在 ZenPie Browser 设置中保存本机桥接程序的配对码");
    };
    let headers = vec![
        header("content-type", "application/json"),
        header(
            "authorization",
            &format!("Bearer {}", http_token(key.trim())),
        ),
    ];
    let url = format!("http://127.0.0.1:{port}/v1/browser");
    let response = http_bounded("POST", &url, headers, Some(&body), 58_000, MAX_REPLY);
    let status = response.as_ref().map_or(503, |(s, _, _)| *s);
    let (outcome, retry) = key_outcome(status, None);
    host::keypool_report(POOL, &id, outcome, retry);
    let raw = match response {
        Err(_) => {
            return mcp_error_result(format!(
                "无法获得本机桥接程序的响应，请检查 zenpie-browser 是否在端口 {port} 运行。操作可能已执行，请先检查页面再重试。"
            ));
        }
        Ok((401 | 403, _, _)) => {
            return mcp_error_result("配对码不匹配，请核对 ZenPie Browser 设置");
        }
        Ok((200, _, raw)) => raw,
        Ok((s, _, _)) => {
            return mcp_error_result(format!("桥接程序返回 HTTP {s}，请检查版本和端口"));
        }
    };
    match serde_json::from_slice::<Value>(&raw) {
        Ok(reply) if reply["content"].is_array() => reply,
        _ => mcp_error_result("桥接响应无效，请检查端口和桥接程序版本"),
    }
}
