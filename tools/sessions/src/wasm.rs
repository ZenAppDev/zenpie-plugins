use crate::{POOL, TOOLS, identity, port, signature, validate, verified};
use serde_json::{Value, json};
use zenpie_plugin::{PluginError, guest::host, result};
use zenpie_plugins_kit::{
    action_call, header, mcp_error_result, mcp_text_result, str_of,
    wasm::{http_bounded, settings},
};

const OFFLINE: &str = "无法连接本机只读助手，请检查助手是否运行、端口是否一致。";
const PAIR: &str = "配对验证失败，请核对本机助手的配对码和端口。";
const INVALID: &str = "只读助手响应无效，请检查版本和端口。";

pub fn call_tool(args: Value) -> Option<Value> {
    let name = str_of(&args, "tool");
    if !TOOLS.contains(&name) {
        return result(Err(PluginError::invalid_input("未知会话工具")));
    }
    let output = (|| {
        let arguments = &args["arguments"];
        validate(name, arguments)?;
        let (agent, caller) = identity(&args["ctx"])?;
        exchange(Some(json!({
            "agent":agent, "caller":caller, "local_mcp_agent":args["ctx"]["local_mcp_agent"],
            "tool":name, "args":arguments
        })))
    })();
    result(Ok(match output {
        Ok(data) => mcp_text_result(&data),
        Err(message) => mcp_error_result(message),
    }))
}

pub fn invoke_action(args: Value) -> Option<Value> {
    let (_, action) = action_call(&args);
    if action != "test-connection" {
        return result(Err(PluginError::unsupported("未知会话设置动作")));
    }
    let reply = exchange(None);
    result(Ok(json!({
        "ok":reply.is_ok(),
        "message":reply.err().unwrap_or("已连接并验证本机助手。测试不会读取会话。")
    })))
}

fn exchange(call: Option<Value>) -> Result<Value, &'static str> {
    let port = port(&settings("default"))?;
    let (id, key) = host::keypool_acquire(POOL)
        .map_err(|_| "请先在 ZenPie Sessions 的 sessions 密钥池中保存配对码")?;
    let reply = request(&format!("http://127.0.0.1:{port}/v1"), key.trim(), call);
    // 连接到其他端口或助手离线时，不要把配对码永久标为失效。
    let outcome = if reply.is_ok() {
        "ok"
    } else {
        "transient-error"
    };
    host::keypool_report(POOL, &id, outcome, None);
    reply
}

fn request(base: &str, key: &str, call: Option<Value>) -> Result<Value, &'static str> {
    if key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(PAIR);
    }
    // 先验证端口上的服务，避免将用户的搜索内容直接交给其他本机进程。
    let headers = vec![header("content-type", "application/json")];
    let (status, _, raw) = http_bounded(
        "POST",
        &format!("{base}/challenge"),
        headers.clone(),
        Some(b"{}"),
        3000,
        1024,
    )
    .map_err(|_| OFFLINE)?;
    if status != 200 {
        return Err(INVALID);
    }
    let challenge: Value = serde_json::from_slice(&raw).map_err(|_| INVALID)?;
    let nonce = verified(key, "challenge", &challenge)
        .filter(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or(PAIR)?;
    let Some(mut call) = call else {
        return Ok(Value::Null);
    };
    call["nonce"] = json!(nonce);
    let body = serde_json::to_vec(&call).map_err(|_| "查询参数无效")?;
    let mut headers = headers;
    headers.push(header(
        "authorization",
        &format!("Session {}", signature(key, "query", &body)),
    ));
    let (status, _, raw) = http_bounded(
        "POST",
        &format!("{base}/query"),
        headers,
        Some(&body),
        45_000,
        512 * 1024,
    )
    .map_err(|_| OFFLINE)?;
    match status {
        200 => {}
        400 => return Err("查询参数无效，请检查引号或分页位置。"),
        401 => return Err(PAIR),
        403 => return Err("当前 Agent 或所选会话来源未获本机助手授权。"),
        404 => return Err("会话编号无效或已过期，请重新搜索。"),
        426 => {
            return Err("当前网关无法确认本机调用身份，请升级网关或按插件说明使用旧版兼容模式。");
        }
        429 => return Err("只读助手正在处理其他查询，请稍后再试。"),
        503 => return Err("暂时无法读取会话，请检查本机助手及目录权限。"),
        _ => return Err(INVALID),
    }
    let envelope: Value = serde_json::from_slice(&raw).map_err(|_| INVALID)?;
    let data = verified(key, &format!("result/{nonce}"), &envelope).ok_or(INVALID)?;
    let value: Value = serde_json::from_str(data).map_err(|_| INVALID)?;
    if !value.is_object() {
        return Err(INVALID);
    }
    Ok(value)
}
