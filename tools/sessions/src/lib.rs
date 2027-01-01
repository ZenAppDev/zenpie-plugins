//! 仅通过用户配对的回环助手跨项目读取已授权客户端的历史对话。Wasm 不接受会话文件路径。
use hmac::{Hmac, KeyInit, Mac};
use serde_json::{Value, json};
use sha2::Sha256;
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::{b64_decode, b64_encode, sha256_hex, str_of};

#[cfg(test)]
mod tests;
mod ui;
#[cfg(target_arch = "wasm32")]
mod wasm;

pub use ui::describe_ui;
pub const PORT: u16 = 3698;
pub const POOL: &str = "sessions";
pub const TOOLS: [&str; 2] = ["search_sessions", "read_session"];
const SPECS: &str = include_str!("../assets/tools.json");

pub fn descriptor(tool: &str) -> Result<Value, PluginError> {
    if !TOOLS.contains(&tool) {
        return Err(PluginError::invalid_input("未知会话工具"));
    }
    let mut specs: Value =
        serde_json::from_str(SPECS).map_err(|_| PluginError::internal("会话工具定义无效"))?;
    let mut spec = specs[tool].take();
    spec["name"] = json!(tool);
    spec["category"] = json!("sessions");
    spec["category_label"] = json!("会话检索");
    spec["keywords"] = json!([
        "sessions",
        "codex",
        "claude",
        "cursor",
        "opencode",
        "kimi",
        "会话",
        "历史记录",
        "对话"
    ]);
    spec["annotations"] = json!({
        "readOnlyHint": true, "destructiveHint": false, "openWorldHint": false
    });
    Ok(spec)
}

pub fn port(config: &Value) -> Result<u16, &'static str> {
    let Some(value) = config.get("port") else {
        return Ok(PORT);
    };
    value
        .as_u64()
        .or_else(|| value.as_str()?.parse().ok())
        .and_then(|n| u16::try_from(n).ok())
        .filter(|n| *n >= 1024)
        .ok_or("只读助手端口应为 1024 到 65535 的整数")
}

fn handle_ok(s: &str) -> bool {
    s.split_once(':').is_some_and(|(agent, id)| {
        matches!(agent, "codex" | "claude" | "cursor" | "opencode" | "kimi")
            && id.len() == 32
            && id
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    })
}

/// 只检查两项工具实际用到的类型。额外字段、路径、调用方和来源配置都不能由参数传入。
pub fn validate(tool: &str, args: &Value) -> Result<(), &'static str> {
    let spec = descriptor(tool).map_err(|_| "未知会话工具")?;
    let schema = &spec["input_schema"];
    let map = args.as_object().ok_or("参数必须是对象")?;
    let required = schema["required"][0].as_str().ok_or("会话工具定义无效")?;
    if !map.contains_key(required) {
        return Err(if required == "query" {
            "请提供搜索关键词 query"
        } else {
            "请提供搜索返回的 session"
        });
    }
    for (key, value) in map {
        let field = &schema["properties"][key];
        let ok = match field["type"].as_str() {
            Some("boolean") => value.is_boolean(),
            Some("integer") => value.as_u64().is_some_and(|n| {
                n >= field["minimum"].as_u64().unwrap_or(0)
                    && n <= field["maximum"].as_u64().unwrap_or(u64::MAX)
            }),
            Some("string") => value.as_str().is_some_and(|s| {
                !s.trim().is_empty()
                    && field["maxLength"]
                        .as_u64()
                        .is_none_or(|n| s.chars().count() <= n as usize)
                    && field["enum"].as_array().is_none_or(|v| v.contains(value))
                    && (key != "session" || handle_ok(s))
            }),
            _ => false,
        };
        if !ok {
            return Err("会话参数无效，请检查关键词、会话编号和分页范围");
        }
    }
    if map.contains_key("find") && (map.contains_key("from") || map.contains_key("offset")) {
        return Err("find 不能与 from 或 offset 同用");
    }
    Ok(())
}

pub fn identity(ctx: &Value) -> Result<(&str, String), &'static str> {
    let agent = str_of(ctx, "agent");
    let key_id = str_of(ctx, "caller_key_id");
    if key_id.trim().is_empty()
        || agent.is_empty()
        || agent.len() > 64
        || !agent
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        return Err("请使用已绑定 Agent 的本机 ZenPie 连接调用会话工具");
    }
    // 新网关在未绑定、网页、转发和未经过工具分配的请求里明确写 null。
    // 缺字段仅表示旧网关，助手默认拒绝，除非手动启用了兼容模式。
    if let Some(local) = ctx.get("local_mcp_agent")
        && local.as_str() != Some(agent)
    {
        return Err("未获本机授权，请检查 Agent 连接和 MCP 工具分配");
    }
    Ok((agent, sha256_hex(key_id.as_bytes())))
}

// 使用助手生成的一次性随机数隔离各次调用，配对码只在本地密钥池中使用。
fn mac(key: &str, purpose: &str, payload: &[u8]) -> Hmac<Sha256> {
    let mut tag = Hmac::<Sha256>::new_from_slice(key.as_bytes()).expect("HMAC 接受任意长度密钥");
    tag.update(b"zenpie-sessions/v1/");
    tag.update(purpose.as_bytes());
    tag.update(b"\n");
    tag.update(payload);
    tag
}

pub fn signature(key: &str, purpose: &str, payload: &[u8]) -> String {
    b64_encode(&mac(key, purpose, payload).finalize().into_bytes())
}

pub fn verified<'a>(key: &str, purpose: &str, envelope: &'a Value) -> Option<&'a str> {
    let data = envelope["data"].as_str()?;
    let proof = b64_decode(envelope["proof"].as_str()?)?;
    mac(key, purpose, data.as_bytes())
        .verify_slice(&proof)
        .ok()?;
    Some(data)
}

zenpie_plugin::abi_section!("tools-plugin");
zenpie_plugin::export!("tools", "discover-tools", discover_tools);
zenpie_plugin::export!("tools", "load-tool-schema", load_tool_schema);
zenpie_plugin::export!("tools", "call-tool", call_tool);
zenpie_plugin::export!("ui-decl", "describe", ui_describe);
zenpie_plugin::export!("ui-decl", "render-view", ui_describe);
zenpie_plugin::export!("ui-decl", "invoke-action", invoke_action);

fn discover_tools(_: Value) -> Option<Value> {
    result(
        TOOLS
            .map(descriptor)
            .into_iter()
            .collect::<Result<Vec<_>, _>>()
            .map(|tools| json!({"tools": tools})),
    )
}

fn load_tool_schema(args: Value) -> Option<Value> {
    result(descriptor(str_of(&args, "tool")))
}

fn ui_describe(_: Value) -> Option<Value> {
    result(serde_json::to_value(describe_ui()).map_err(|_| PluginError::internal("会话设置无效")))
}

#[cfg(target_arch = "wasm32")]
use wasm::{call_tool, invoke_action};
#[cfg(not(target_arch = "wasm32"))]
fn call_tool(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn invoke_action(_: Value) -> Option<Value> {
    None
}
