use std::sync::OnceLock;

use serde_json::{Map, Value, json};

pub const RECORD_TOOL: &str = "record";

pub const ACTION_ORDER: &[&str] = &[
    "tabs",
    "tab_new",
    "tab_select",
    "tab_close",
    "browsers",
    "use_browser",
    "navigate",
    "back",
    "forward",
    "reload",
    "snapshot",
    "click",
    "type",
    "press",
    "hover",
    "select",
    "scroll",
    "drag",
    "upload",
    "wait",
    "screenshot",
    "evaluate",
    "text",
    "console",
    "dialog",
    "record_start",
    "record_stop",
];

const DIRECT_TOOLS: &[&str] = &[
    "browser_tabs",
    "browser_navigate",
    "browser_snapshot",
    "browser_click",
    "browser_type",
    "browser_press",
    "browser_hover",
    "browser_select",
    "browser_scroll",
    "browser_drag",
    "browser_upload",
    "browser_wait",
    "browser_screenshot",
    "browser_evaluate",
    "browser_text",
    "browser_console",
    "browser_dialog",
];

pub const BROWSER_INSTRUCTIONS: &str = "\
ZenPie Browser acts in the user's real Chromium browser (Chrome, Edge, Brave, Arc, Vivaldi) \
inside isolated background \"ZenPie\" tab groups, reusing the user's signed-in sessions \
without hijacking or closing the user's own tabs.\n\
- Read pages with `action: \"snapshot\"` (accessibility tree with stable `e1`, `e2` refs); \
mutating actions (`navigate`, `click`, `type`, `press`, `select`, `scroll`, `drag`, `upload`) \
wait for the page to settle and already return the updated snapshot.\n\
- Pass `screenshot: true` on any action (or call `action: \"screenshot\"`) only when visual layout, \
canvas/chart content, or an unreadable cross-origin frame needs to be inspected.\n\
- If an action reports `STALE_REF` or `AMBIGUOUS`, take a fresh `snapshot` and pick the new ref. \
If a click reports `NO_EFFECT` or `OUTCOME_UNKNOWN`, inspect via `snapshot` or `screenshot` \
before retrying — never click a purchase, payment, send, or delete button twice blindly.\n\
- Use `record_start` before a multi-step flow and `record_stop` afterwards when the user wants \
an MP4 or GIF replay of what was done.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnfoldedCall {
    pub action: String,
    pub tool: String,
    pub args: Value,
    pub want_screenshot: bool,
}

pub fn is_direct_extension_tool(name: &str) -> bool {
    DIRECT_TOOLS.contains(&name)
}

pub fn browser_tool_schema() -> Value {
    static SCHEMA: OnceLock<Value> = OnceLock::new();
    SCHEMA.get_or_init(build_browser_tool_schema).clone()
}

fn build_browser_tool_schema() -> Value {
    let str_p = |desc: &str| json!({ "type": "string", "description": desc });
    let bool_p = |desc: &str| json!({ "type": "boolean", "description": desc });
    let num_p = |desc: &str| json!({ "type": "number", "description": desc });
    let arr_p = |desc: &str| {
        json!({
            "type": "array",
            "items": { "type": "string" },
            "description": desc
        })
    };

    let mut props = Map::new();
    props.insert(
        "action".into(),
        json!({ "type": "string", "enum": ACTION_ORDER }),
    );
    props.insert(
        "tab".into(),
        str_p("t123 from tabs. Defaults to this session's tab, or opens a new background tab."),
    );
    props.insert(
        "ref".into(),
        str_p("Element ref from the latest snapshot (e.g. e12)."),
    );
    props.insert(
        "url".into(),
        str_p("navigate / tab_new target URL, or substring for wait."),
    );
    props.insert(
        "text".into(),
        str_p("type: text to enter; wait: substring to wait for."),
    );
    props.insert(
        "front".into(),
        bool_p("tab_new: bring tab to front (only when user explicitly asked to watch)."),
    );
    props.insert(
        "browser".into(),
        str_p("use_browser: browser id from browsers (b1, b2) or name (Chrome, Edge)."),
    );
    props.insert(
        "interactive".into(),
        bool_p("snapshot: include only actionable elements and headings."),
    );
    props.insert(
        "maxChars".into(),
        num_p("snapshot / text: character limit."),
    );
    props.insert("double".into(), bool_p("click: double-click."));
    props.insert(
        "button".into(),
        json!({ "type": "string", "enum": ["left", "right", "middle"] }),
    );
    props.insert(
        "modifiers".into(),
        json!({ "type": "array", "items": { "type": "string", "enum": ["Alt", "Control", "Meta", "Shift"] } }),
    );
    props.insert(
        "clear".into(),
        bool_p("type: replace existing field value (default true)."),
    );
    props.insert("submit".into(), bool_p("type: press Enter afterwards."));
    props.insert(
        "key".into(),
        str_p("press: key or chord (Enter, Escape, Control+a, Meta+k)."),
    );
    props.insert("values".into(), arr_p("select: option values or labels."));
    props.insert(
        "direction".into(),
        json!({ "type": "string", "enum": ["down", "up", "left", "right"], "description": "scroll direction; omit with ref to scroll element into view." }),
    );
    props.insert("amount".into(), num_p("scroll distance in pixels."));
    props.insert("from".into(), str_p("drag: source element ref."));
    props.insert("to".into(), str_p("drag: target element ref."));
    props.insert(
        "paths".into(),
        arr_p("upload: local file paths inside the configured upload root."),
    );
    props.insert(
        "textGone".into(),
        str_p("wait: substring that must disappear from the page."),
    );
    props.insert(
        "seconds".into(),
        num_p("wait: fixed pause in seconds (max 60)."),
    );
    props.insert(
        "timeout".into(),
        num_p("wait: timeout in seconds (default 10, max 60)."),
    );
    props.insert(
        "fullPage".into(),
        bool_p("screenshot: capture full scrollable document."),
    );
    props.insert(
        "png".into(),
        bool_p("screenshot: lossless PNG instead of JPEG."),
    );
    props.insert(
        "script".into(),
        str_p("evaluate: JS expression or function (called with ref's element when ref is given)."),
    );
    props.insert(
        "level".into(),
        json!({ "type": "string", "enum": ["all", "errors", "network"] }),
    );
    props.insert("limit".into(), num_p("console: max recent messages."));
    props.insert(
        "accept".into(),
        bool_p("dialog: accept (default true) or dismiss."),
    );
    props.insert("promptText".into(), str_p("dialog: prompt input text."));
    props.insert(
        "format".into(),
        json!({ "type": "string", "enum": ["mp4", "gif"], "description": "record_stop: mp4 (default) or gif." }),
    );
    props.insert(
        "screenshot".into(),
        bool_p("Attach a compact JPEG preview of the tab after the action."),
    );

    json!({
        "name": "browser",
        "title": "Browser",
        "description": "Act in the user's own browser, in tabs of your own opened behind the one they are looking at, inside an isolated ZenPie tab group; naming one of the user's own tabs opens its page in a background tab of your own. Actions and their arguments:\n\
    tabs: list open tabs. tab_new [url, front]. tab_select [tab]. tab_close [tab]. browsers: list connected browsers. use_browser [browser].\n\
    navigate [url]. back. forward. reload.\n\
    snapshot [interactive, ref, maxChars]: accessibility tree with a ref (e1, e2, ...) on each actionable element.\n\
    click [ref, double, button, modifiers]. type [ref, text, clear, submit]. press [key, ref]. hover [ref]. select [ref, values]. scroll [direction, amount, ref]. drag [from, to]. upload [ref, paths].\n\
    wait [text, textGone, url, seconds, timeout]. screenshot [ref, fullPage, png]. evaluate [script, ref]. text [maxChars]: visible page text. console [level, limit]. dialog [accept, promptText].\n\
    record_start: capture an annotated window frame after each page-changing action. record_stop [format]: encode captured frames as an MP4 or GIF download link.\n\
    Every action accepts tab, and screenshot: true to attach a downscaled JPEG preview to its answer.",
        "inputSchema": {
            "type": "object",
            "properties": Value::Object(props),
            "required": ["action"]
        },
        "annotations": {
            "readOnlyHint": false,
            "openWorldHint": true
        }
    })
}

pub fn unfold_call(raw_args: &Value) -> Result<UnfoldedCall, String> {
    let mut map: Map<String, Value> = match raw_args {
        Value::Null => Map::new(),
        Value::Object(m) => m.clone(),
        _ => return Err("BAD_ARGS: the arguments aren't a JSON object".to_string()),
    };
    let action = map
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let (tool, preset): (&str, Option<(&str, &str)>) = match action.as_str() {
        "tabs" => ("browser_tabs", None),
        "tab_new" => ("browser_tabs", Some(("action", "new"))),
        "tab_select" => ("browser_tabs", Some(("action", "select"))),
        "tab_close" => ("browser_tabs", Some(("action", "close"))),
        "browsers" => ("browser_tabs", Some(("action", "browsers"))),
        "use_browser" => ("browser_tabs", Some(("action", "use"))),
        "navigate" => ("browser_navigate", None),
        "back" => ("browser_navigate", Some(("go", "back"))),
        "forward" => ("browser_navigate", Some(("go", "forward"))),
        "reload" => ("browser_navigate", Some(("go", "reload"))),
        "snapshot" => ("browser_snapshot", None),
        "click" => ("browser_click", None),
        "type" => ("browser_type", None),
        "press" => ("browser_press", None),
        "hover" => ("browser_hover", None),
        "select" => ("browser_select", None),
        "scroll" => ("browser_scroll", None),
        "drag" => ("browser_drag", None),
        "upload" => ("browser_upload", None),
        "wait" => ("browser_wait", None),
        "screenshot" => ("browser_screenshot", None),
        "evaluate" => ("browser_evaluate", None),
        "text" => ("browser_text", None),
        "console" => ("browser_console", None),
        "dialog" => ("browser_dialog", None),
        "record_start" => (RECORD_TOOL, Some(("action", "start"))),
        "record_stop" => (RECORD_TOOL, Some(("action", "stop"))),
        _ => {
            return Err(format!(
                "BAD_ARGS: action must be one of {}",
                ACTION_ORDER.join(", ")
            ));
        }
    };
    let want_screenshot = map
        .remove("screenshot")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    map.remove("action");
    if let Some((k, v)) = preset {
        map.insert(k.to_string(), Value::String(v.to_string()));
    }
    Ok(UnfoldedCall {
        action,
        tool: tool.to_string(),
        args: Value::Object(map),
        want_screenshot,
    })
}

pub fn rewrite_tool_mentions(result: &mut Value) {
    let Some(items) = result.get_mut("content").and_then(Value::as_array_mut) else {
        return;
    };
    for item in items {
        if item.get("type").and_then(Value::as_str) == Some("text")
            && let Some(s) = item.get("text").and_then(Value::as_str)
            && s.contains("browser_")
        {
            item["text"] = Value::String(rewrite_text(s));
        }
    }
}

pub fn rewrite_status_prefix(result: &mut Value, is_tabs_list: bool) {
    if result.get("isError").and_then(Value::as_bool) == Some(true) {
        rewrite_tool_mentions(result);
        return;
    }
    let Some(items) = result.get_mut("content").and_then(Value::as_array_mut) else {
        return;
    };
    for item in items {
        if item.get("type").and_then(Value::as_str) != Some("text") {
            continue;
        }
        let Some(s) = item.get("text").and_then(Value::as_str) else {
            continue;
        };
        if !s.contains("browser_") {
            continue;
        }
        let updated = if is_tabs_list {
            match s.split_once('\n') {
                Some((head, rest)) => format!("{}\n{rest}", rewrite_text(head)),
                None => rewrite_text(s),
            }
        } else if let Some(pos) = s.find("\n\nTab t") {
            let (head, rest) = s.split_at(pos);
            format!("{}{rest}", rewrite_text(head))
        } else {
            rewrite_text(s)
        };
        item["text"] = Value::String(updated);
    }
}

pub fn rewrite_text(input: &str) -> String {
    if !input.contains("browser_") {
        return input.to_string();
    }
    let mut s = input
        .replace("browser_tabs with action new", "the tab_new action")
        .replace("browser_tabs with action browsers", "the browsers action")
        .replace(
            "browser_tabs with action use and browser",
            "the use_browser action with browser",
        )
        .replace("browser_tabs with action use", "the use_browser action")
        .replace("browser_tabs select", "the tab_select action");
    for &(tool, action) in &[
        ("browser_tabs", "tabs"),
        ("browser_navigate", "navigate"),
        ("browser_snapshot", "snapshot"),
        ("browser_click", "click"),
        ("browser_type", "type"),
        ("browser_press", "press"),
        ("browser_hover", "hover"),
        ("browser_select", "select"),
        ("browser_scroll", "scroll"),
        ("browser_drag", "drag"),
        ("browser_upload", "upload"),
        ("browser_wait", "wait"),
        ("browser_screenshot", "screenshot"),
        ("browser_evaluate", "evaluate"),
        ("browser_text", "text"),
        ("browser_console", "console"),
        ("browser_dialog", "dialog"),
    ] {
        s = s.replace(tool, &format!("the {action} action"));
    }
    s
}

pub fn tool_result(text: impl Into<String>, is_error: bool) -> Value {
    json!({
        "content": [{ "type": "text", "text": text.into() }],
        "isError": is_error,
    })
}
