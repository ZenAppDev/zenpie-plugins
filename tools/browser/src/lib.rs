//! `tools-browser`：ZenPie 受控浏览器自动化工具插件（`tools` 多例槽位，ABI `1.2`）。
//!
//! 导出单个标准 MCP 工具 `browser`（27 项操作），经宿主受控 `browser_relay` 通道与用户浏览器内的
//! MV3 扩展通信；提供无障碍快照、纯 Rust 截图缩放（最长边 ≤ 1024 JPEG）与带动作条的 GIF / H.264 MP4 录屏。

pub mod action;
pub mod engine;
mod font5x7;
pub mod media;
#[cfg(test)]
mod tests;
pub mod ui;
#[cfg(target_arch = "wasm32")]
mod wasm;

use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;

pub use action::{ALL_ACTIONS, Action, ValidatedCall, validate_and_normalize};
pub use engine::{
    BROWSER_CALL_TIMEOUT_MS, BrowserConnection, BrowserIo, META_MEDIA_BLOBS, SessionScope,
    execute_browser_tool, parse_connections, select_connection,
};
pub use media::{
    HARD_MAX_ENCODED_MEDIA_BYTES, MediaSettings, ProcessedImage, check_encoded_media_size,
    encode_gif, encode_mp4, process_screenshot, render_recording_frame,
};
pub use ui::{
    UI_ACTION_DOWNLOAD_ZIP, UI_ACTION_INSTALL, UI_ACTION_REFRESH_STATUS, describe_ui,
    describe_ui_live, execute_ui_action,
};

/// 导出的唯一 MCP 工具名称。
pub const BROWSER_TOOL: &str = "browser";

/// 构造 `browser` 单工具的 JSON Schema（覆盖全部 27 项动作与参数）。
pub fn browser_input_schema() -> Value {
    let mut p = Map::new();
    let str_prop = |desc: &str| json!({"type": "string", "description": desc});
    let bool_prop = |desc: &str| json!({"type": "boolean", "description": desc});
    let num_prop = |desc: &str| json!({"type": "number", "description": desc});
    let int_prop = |min: u64, max: u64, desc: &str| json!({"type": "integer", "minimum": min, "maximum": max, "description": desc});

    p.insert(
        "action".into(),
        json!({
            "type": "string",
            "enum": ALL_ACTIONS,
            "description": "要执行的浏览器操作（27 项）：browsers, use_browser, navigate, back, forward, reload, snapshot, screenshot, click, fill, type, press, hover, select, scroll, drag, evaluate, wait, tabs, new_tab, switch_tab, close_tab, resize, console, network, record_start, record_stop。"
        }),
    );
    p.insert(
        "conn_id".into(),
        str_prop("use_browser：目标连接 ID（如 b1）。"),
    );
    p.insert(
        "browser".into(),
        str_prop("use_browser：目标连接 ID 或浏览器名称关键字（如 Edge / Chrome）。"),
    );
    p.insert(
        "tab_id".into(),
        str_prop("目标标签页 ID（如 t123）；缺省使用当前会话专属标签页。"),
    );
    p.insert("tab".into(), str_prop("tab_id 的别名。"));
    p.insert("url".into(), str_prop("navigate / new_tab：目标网址（仅 http/https/about:blank）；wait：等待 URL 包含此子串。"));
    p.insert(
        "ref".into(),
        str_prop("来自最新 snapshot 的元素引用（如 e12）。"),
    );
    p.insert(
        "x".into(),
        num_prop("click / hover：视口 X 坐标（未提供 ref 时使用）。"),
    );
    p.insert(
        "y".into(),
        num_prop("click / hover：视口 Y 坐标（未提供 ref 时使用）。"),
    );
    p.insert("button".into(), json!({"type": "string", "enum": ["left", "right", "middle"], "description": "click：鼠标按键。"}));
    p.insert("double".into(), bool_prop("click：是否双击。"));
    p.insert(
        "click_count".into(),
        int_prop(1, 3, "click：连续点击次数。"),
    );
    p.insert("modifiers".into(), json!({"type": "array", "items": {"type": "string", "enum": ["Alt", "Control", "Meta", "Shift"]}, "description": "click / press：修饰键列表。"}));
    p.insert(
        "value".into(),
        str_prop("fill：填充值；select：单个选项值或文本。"),
    );
    p.insert("values".into(), json!({"type": "array", "items": {"type": "string"}, "description": "select：要选中的选项值或标签数组。"}));
    p.insert(
        "text".into(),
        str_prop("type：输入文本；wait：等待页面出现该文本。"),
    );
    p.insert(
        "text_gone".into(),
        str_prop("wait：等待页面不再包含该文本。"),
    );
    p.insert(
        "clear".into(),
        bool_prop("type：输入前清空；console / network：读取后清空缓存。"),
    );
    p.insert("submit".into(), bool_prop("type：输入后按 Enter 提交。"));
    p.insert("slowly".into(), bool_prop("type：逐字符输入。"));
    p.insert(
        "delay_ms".into(),
        int_prop(0, 500, "type：逐字符间隔毫秒数。"),
    );
    p.insert(
        "key".into(),
        str_prop("press：按键或组合键（如 Enter、Control+a）。"),
    );
    p.insert("direction".into(), json!({"type": "string", "enum": ["up", "down", "left", "right"], "description": "scroll：滚动方向。"}));
    p.insert(
        "amount".into(),
        int_prop(1, 20_000, "scroll：滚动像素距离。"),
    );
    p.insert("delta_x".into(), num_prop("scroll：水平滚动增量。"));
    p.insert("delta_y".into(), num_prop("scroll：垂直滚动增量。"));
    p.insert("from".into(), str_prop("drag：起始元素 ref。"));
    p.insert("to".into(), str_prop("drag：目标元素 ref。"));
    p.insert("from_x".into(), num_prop("drag：起点 X 坐标。"));
    p.insert("from_y".into(), num_prop("drag：起点 Y 坐标。"));
    p.insert("to_x".into(), num_prop("drag：终点 X 坐标。"));
    p.insert("to_y".into(), num_prop("drag：终点 Y 坐标。"));
    p.insert(
        "expression".into(),
        str_prop("evaluate：要在页面中执行的 JavaScript 表达式或函数。"),
    );
    p.insert("script".into(), str_prop("evaluate：expression 的别名。"));
    p.insert(
        "selector".into(),
        str_prop("wait：等待匹配的 CSS 选择器出现。"),
    );
    p.insert("load_state".into(), json!({"type": "string", "enum": ["interactive", "complete"], "description": "wait：等待页面加载状态。"}));
    p.insert("seconds".into(), json!({"type": "number", "minimum": 0, "maximum": 60, "description": "wait：固定等待秒数（上限 60s）。"}));
    p.insert(
        "ms".into(),
        int_prop(0, 60_000, "wait：固定等待毫秒数（上限 60000ms）。"),
    );
    p.insert("timeout".into(), json!({"type": "number", "minimum": 0.1, "maximum": 60, "description": "wait：条件等待超时秒数（上限 60s）。"}));
    p.insert(
        "timeout_ms".into(),
        int_prop(100, 60_000, "wait：条件等待超时毫秒数（上限 60000ms）。"),
    );
    p.insert(
        "interactive".into(),
        bool_prop("snapshot：仅返回可交互元素与标题。"),
    );
    p.insert(
        "max_chars".into(),
        int_prop(500, 200_000, "snapshot：返回文本最大字符数。"),
    );
    p.insert("full_page".into(), bool_prop("screenshot：是否截取整页。"));
    p.insert(
        "ignore_cache".into(),
        bool_prop("reload：是否忽略缓存刷新。"),
    );
    p.insert(
        "active".into(),
        bool_prop("new_tab：是否立即切到前台（默认后台打开）。"),
    );
    p.insert(
        "focus".into(),
        bool_prop("switch_tab：是否同时激活前台显示。"),
    );
    p.insert(
        "width".into(),
        int_prop(200, 3840, "resize：目标视口宽度。"),
    );
    p.insert(
        "height".into(),
        int_prop(200, 2160, "resize：目标视口高度。"),
    );
    p.insert("level".into(), json!({"type": "string", "enum": ["all", "log", "info", "warn", "error", "debug", "errors"], "description": "console：日志级别过滤。"}));
    p.insert(
        "status_min".into(),
        int_prop(100, 599, "network：最小 HTTP 状态码过滤。"),
    );
    p.insert(
        "url_contains".into(),
        str_prop("network：按 URL 子串过滤请求。"),
    );
    p.insert(
        "failed_only".into(),
        bool_prop("network：仅返回失败或 >=400 的请求。"),
    );
    p.insert(
        "limit".into(),
        int_prop(1, 500, "console / network：返回最近条数上限。"),
    );
    p.insert("format".into(), json!({"type": "string", "enum": ["mp4", "gif"], "description": "record_stop：录屏导出格式（mp4 或 gif）。"}));
    p.insert(
        "screenshot".into(),
        bool_prop("是否在本次动作响应中额外附带一张当前视口截图。"),
    );

    json!({
        "type": "object",
        "properties": Value::Object(p),
        "required": ["action"]
    })
}

/// 构造 `Slot::Tools` 标准工具描述符。
pub fn tool_descriptor(tool: &str) -> Result<Value, PluginError> {
    if tool != BROWSER_TOOL {
        return Err(PluginError::invalid_input(format!(
            "tools-browser 未知工具 `{tool}`"
        )));
    }
    Ok(json!({
        "name": BROWSER_TOOL,
        "title": "Browser",
        "description": "在受控隔离标签组中操作用户的真实浏览器，支持 27 项操作：连接管理（browsers / use_browser）、导航（navigate / back / forward / reload）、页面感知（snapshot / screenshot / console / network）、交互（click / fill / type / press / hover / select / scroll / drag / evaluate / wait）、标签与视口（tabs / new_tab / switch_tab / close_tab / resize）以及带动作条的录屏导出（record_start / record_stop）。",
        "category": "browser",
        "input_schema": browser_input_schema(),
        "annotations": {
            "readOnlyHint": false,
            "openWorldHint": true
        }
    }))
}

/// `tools#discover-tools` 返回载荷：`{"tools": [...]}`。
pub fn discover_tools_response() -> Value {
    let tool = tool_descriptor(BROWSER_TOOL).unwrap_or_else(|_| json!({}));
    json!({ "tools": [tool] })
}

zenpie_plugin::abi_section_1_2!("tools-plugin");
zenpie_plugin::export_1_2!("tools", "discover-tools", discover_tools);
zenpie_plugin::export_1_2!("tools", "load-tool-schema", load_tool_schema);
zenpie_plugin::export_1_2!("tools", "call-tool", call_tool);
zenpie_plugin::export_1_2!("ui-decl", "describe", ui_describe);
zenpie_plugin::export_1_2!("ui-decl", "render-view", ui_describe);
zenpie_plugin::export_1_2!("ui-decl", "invoke-action", invoke_action);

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
