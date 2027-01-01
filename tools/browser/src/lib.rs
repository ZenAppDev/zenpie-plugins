//! ZenPie Browser 通过本机桥接程序将工具调用交给用户配对的浏览器。

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use zenpie_plugin::PluginError;
use zenpie_plugins_kit::str_of;

#[cfg(test)]
mod tests;
mod ui;
#[cfg(target_arch = "wasm32")]
mod wasm;

pub use ui::describe_ui;

pub const PORT: u16 = 3697;
pub const POOL: &str = "browser";
pub const MAX_REQUEST: usize = 512 * 1024;
pub const MAX_REPLY: usize = 6 * 1024 * 1024;

const SCHEMA: &str = include_str!("../assets/extension/schema.json");
const DESCRIPTION: &str = "Use your own background tabs in the user's paired Chrome or Microsoft Edge. Call browsers to list connections, then use_browser with Chrome, Edge or a listed id like b1 to switch for this session. Selecting a user's tab opens a copy. Only use front=true when asked. Use the same optional session name across calls for parallel tasks.\n\
tabs, tab_new(url?, front?), tab_select(tab), tab_close(tab?), browsers, use_browser(browser), navigate(url), back, forward, reload.\n\
snapshot(interactive?, ref?, maxChars?) returns an accessibility tree. Use its e12-style refs for click(ref, double?, button?, modifiers?), type(ref, text, clear?, submit?, slowly?), press(key, ref?), hover(ref), select(ref, values), scroll(direction?, amount?, ref?), drag(from, to), upload(ref, paths).\n\
wait(text?, textGone?, url?, seconds?, timeout?), screenshot(ref?, fullPage?, png?, width?, height?, scale?, mobile?), evaluate(script, ref?), text(maxChars?), console(level?, limit?), dialog(accept?, promptText?). Add screenshot=true to an action for a preview. Read snapshot again for a full page instead of changes.\n\
record_start and record_stop(format=mp4|gif) produce a temporary local download. run(code, args?) takes an async JavaScript function body. Each await browser.<action>({...}) returns text or throws. Example: const [el] = await browser.find('Search'); await browser.click(el.ref); return await browser.text().";

pub fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        write!(&mut out, "{b:02x}").expect("写入字符串");
    }
    out
}

pub fn descriptor(tool: &str) -> Result<Value, PluginError> {
    if tool != "browser" {
        return Err(PluginError::invalid_input("未知浏览器工具"));
    }
    let schema: Value = serde_json::from_str(SCHEMA)
        .map_err(|e| PluginError::internal(format!("浏览器工具参数定义无效，{e}")))?;
    Ok(json!({
        "name": "browser", "title": "ZenPie Browser", "description": DESCRIPTION,
        "input_schema": schema, "category": "browser", "category_label": "浏览器",
        "keywords": ["browser", "chrome", "edge", "浏览器", "快照", "截图"],
        "annotations": {"readOnlyHint": false, "openWorldHint": true, "destructiveHint": true}
    }))
}

/// 会话由网关注入的调用方和 Agent 限定，工具参数只能在自己的范围内再分组。
pub fn session_id(ctx: &Value, args: &Value) -> String {
    let identity = (
        str_of(ctx, "caller_key_id"),
        str_of(ctx, "agent"),
        str_of(ctx, "session_id"),
        str_of(args, "session"),
    );
    let digest = Sha256::digest(serde_json::to_vec(&identity).unwrap_or_default());
    hex(&digest)
}

/// HTTP 请求只携带派生的调用凭证，不能拿它替浏览器通过 WebSocket 验证。
pub fn http_token(key: &str) -> String {
    let digest = Sha256::digest(format!("zenpie-browser/http/v1/{key}"));
    hex(&digest)
}

pub fn port(settings: &Value) -> Result<u16, &'static str> {
    match settings.get("port") {
        None | Some(Value::Null) => Ok(PORT),
        Some(p) => p
            .as_u64()
            .or_else(|| p.as_str()?.parse().ok())
            .and_then(|n| u16::try_from(n).ok())
            .filter(|n| *n >= 1024)
            .ok_or("桥接端口应为 1024 到 65535 的整数"),
    }
}

fn conforms(v: &Value, spec: &Value) -> bool {
    let kind_ok = match spec["type"].as_str() {
        Some("string") => v.as_str().is_some_and(|s| {
            spec["maxLength"]
                .as_u64()
                .is_none_or(|n| s.chars().count() <= n as usize)
        }),
        Some("boolean") => v.is_boolean(),
        Some("integer" | "number") => v.as_f64().is_some_and(|n| {
            (spec["type"] != "integer" || n.fract() == 0.0)
                && spec["minimum"].as_f64().is_none_or(|min| n >= min)
                && spec["exclusiveMinimum"].as_f64().is_none_or(|min| n > min)
                && spec["maximum"].as_f64().is_none_or(|max| n <= max)
        }),
        Some("array") => v.as_array().is_some_and(|a| {
            a.len() >= spec["minItems"].as_u64().unwrap_or(0) as usize
                && a.iter().all(|item| conforms(item, &spec["items"]))
        }),
        _ => true,
    };
    kind_ok && spec["enum"].as_array().is_none_or(|a| a.contains(v))
}

/// 在任何可能改变页面的行为之前检查参数，包括附加截图的尺寸。
pub fn validate(args: &Value) -> Result<(), String> {
    let obj = args.as_object().ok_or("调用参数应为对象")?;
    let schema: Value = serde_json::from_str(SCHEMA).map_err(|e| e.to_string())?;
    for (name, v) in obj {
        let spec = schema["properties"]
            .get(name)
            .ok_or_else(|| format!("未知参数 {name}"))?;
        if !conforms(v, spec) {
            return Err(format!("参数 {name} 的类型或取值不正确"));
        }
    }
    let action = args["action"].as_str().ok_or("缺少 action")?;
    let required: &[&str] = match action {
        "tab_select" => &["tab"],
        "use_browser" => &["browser"],
        "navigate" => &["url"],
        "click" | "hover" => &["ref"],
        "type" => &["ref", "text"],
        "press" => &["key"],
        "select" => &["ref", "values"],
        "drag" => &["from", "to"],
        "upload" => &["ref", "paths"],
        "evaluate" => &["script"],
        "run" => &["code"],
        _ => &[],
    };
    for &name in required {
        if !obj.contains_key(name)
            || (name != "text" && args[name].as_str().is_some_and(|s| s.trim().is_empty()))
        {
            return Err(format!("{action} 需要参数 {name}"));
        }
    }
    if action == "wait"
        && !obj.contains_key("seconds")
        && !["text", "textGone", "url"]
            .iter()
            .any(|name| args[name].as_str().is_some_and(|s| !s.is_empty()))
    {
        return Err("wait 需要 text、textGone、url 或 seconds".into());
    }
    if let Some(tab) = args["tab"].as_str() {
        let id = tab.trim().strip_prefix(['t', 'T']).unwrap_or(tab.trim());
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) || id.parse::<i32>().is_err() {
            return Err("请使用 tabs 返回的标签编号，如 t123".into());
        }
    }
    if let (Some(width), Some(height)) = (args["width"].as_f64(), args["height"].as_f64()) {
        let scale = args["scale"].as_f64().unwrap_or(1.0);
        if width * height * scale * scale > 40_000_000.0 {
            return Err("截图超过 4000 万像素，请减小尺寸或倍率".into());
        }
    }
    if action != "screenshot"
        && args["screenshot"] != true
        && ["width", "height", "scale", "mobile"]
            .iter()
            .any(|k| obj.contains_key(*k))
    {
        return Err("只有截图动作或 screenshot=true 可以指定屏幕尺寸".into());
    }
    Ok(())
}

zenpie_plugin::abi_section!("tools-plugin");
zenpie_plugin::export!("tools", "discover-tools", discover_tools);
zenpie_plugin::export!("tools", "load-tool-schema", load_tool_schema);
zenpie_plugin::export!("tools", "call-tool", call_tool);
zenpie_plugin::export!("ui-decl", "describe", ui_describe);
zenpie_plugin::export!("ui-decl", "render-view", ui_describe);
zenpie_plugin::export!("ui-decl", "invoke-action", invoke_action);

#[cfg(target_arch = "wasm32")]
use wasm::{call_tool, discover_tools, invoke_action, load_tool_schema, ui_describe};

#[cfg(not(target_arch = "wasm32"))]
fn discover_tools(_: Value) -> Option<Value> {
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
