//! `tools-browser` 的 27 项动作定义、严格参数校验、归一化与 `browser_<action>` 映射。

use serde_json::{Map, Value, json};

/// 单次动作中允许的最大脚本长度（64 KiB）。
pub const MAX_SCRIPT_BYTES: usize = 64 * 1024;
/// 单次 `wait` 允许的最大等待时长（60 秒，严格小于 95 秒单次中继调用预算）。
pub const MAX_WAIT_MS: u64 = 60_000;
/// `snapshot` 返回字符上限范围。
pub const MIN_SNAPSHOT_CHARS: u64 = 500;
pub const MAX_SNAPSHOT_CHARS: u64 = 200_000;
/// `resize` 视口尺寸允许范围。
pub const MIN_VIEWPORT_DIM: u64 = 200;
pub const MAX_VIEWPORT_WIDTH: u64 = 3840;
pub const MAX_VIEWPORT_HEIGHT: u64 = 2160;
/// `console` / `network` 日志条数上限。
pub const MAX_LOG_LIMIT: u64 = 500;

/// 全部 27 项支持动作的名称列表（顺序与工具输入 Schema 枚举保持一致）。
pub const ALL_ACTIONS: [&str; 27] = [
    "browsers",
    "use_browser",
    "navigate",
    "back",
    "forward",
    "reload",
    "snapshot",
    "screenshot",
    "click",
    "fill",
    "type",
    "press",
    "hover",
    "select",
    "scroll",
    "drag",
    "evaluate",
    "wait",
    "tabs",
    "new_tab",
    "switch_tab",
    "close_tab",
    "resize",
    "console",
    "network",
    "record_start",
    "record_stop",
];

/// 受控浏览器工具支持的 27 种动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Browsers,
    UseBrowser,
    Navigate,
    Back,
    Forward,
    Reload,
    Snapshot,
    Screenshot,
    Click,
    Fill,
    Type,
    Press,
    Hover,
    Select,
    Scroll,
    Drag,
    Evaluate,
    Wait,
    Tabs,
    NewTab,
    SwitchTab,
    CloseTab,
    Resize,
    Console,
    Network,
    RecordStart,
    RecordStop,
}

impl Action {
    /// 解析动作名；未知动作返回 `None`。
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "browsers" => Some(Self::Browsers),
            "use_browser" => Some(Self::UseBrowser),
            "navigate" => Some(Self::Navigate),
            "back" => Some(Self::Back),
            "forward" => Some(Self::Forward),
            "reload" => Some(Self::Reload),
            "snapshot" => Some(Self::Snapshot),
            "screenshot" => Some(Self::Screenshot),
            "click" => Some(Self::Click),
            "fill" => Some(Self::Fill),
            "type" => Some(Self::Type),
            "press" => Some(Self::Press),
            "hover" => Some(Self::Hover),
            "select" => Some(Self::Select),
            "scroll" => Some(Self::Scroll),
            "drag" => Some(Self::Drag),
            "evaluate" => Some(Self::Evaluate),
            "wait" => Some(Self::Wait),
            "tabs" => Some(Self::Tabs),
            "new_tab" => Some(Self::NewTab),
            "switch_tab" => Some(Self::SwitchTab),
            "close_tab" => Some(Self::CloseTab),
            "resize" => Some(Self::Resize),
            "console" => Some(Self::Console),
            "network" => Some(Self::Network),
            "record_start" => Some(Self::RecordStart),
            "record_stop" => Some(Self::RecordStop),
            _ => None,
        }
    }

    /// 规范动作名。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Browsers => "browsers",
            Self::UseBrowser => "use_browser",
            Self::Navigate => "navigate",
            Self::Back => "back",
            Self::Forward => "forward",
            Self::Reload => "reload",
            Self::Snapshot => "snapshot",
            Self::Screenshot => "screenshot",
            Self::Click => "click",
            Self::Fill => "fill",
            Self::Type => "type",
            Self::Press => "press",
            Self::Hover => "hover",
            Self::Select => "select",
            Self::Scroll => "scroll",
            Self::Drag => "drag",
            Self::Evaluate => "evaluate",
            Self::Wait => "wait",
            Self::Tabs => "tabs",
            Self::NewTab => "new_tab",
            Self::SwitchTab => "switch_tab",
            Self::CloseTab => "close_tab",
            Self::Resize => "resize",
            Self::Console => "console",
            Self::Network => "network",
            Self::RecordStart => "record_start",
            Self::RecordStop => "record_stop",
        }
    }

    /// 映射到扩展侧的命令名：`browser_<action>`。
    pub const fn extension_command(self) -> &'static str {
        match self {
            Self::Browsers => "browser_browsers",
            Self::UseBrowser => "browser_use_browser",
            Self::Navigate => "browser_navigate",
            Self::Back => "browser_back",
            Self::Forward => "browser_forward",
            Self::Reload => "browser_reload",
            Self::Snapshot => "browser_snapshot",
            Self::Screenshot => "browser_screenshot",
            Self::Click => "browser_click",
            Self::Fill => "browser_fill",
            Self::Type => "browser_type",
            Self::Press => "browser_press",
            Self::Hover => "browser_hover",
            Self::Select => "browser_select",
            Self::Scroll => "browser_scroll",
            Self::Drag => "browser_drag",
            Self::Evaluate => "browser_evaluate",
            Self::Wait => "browser_wait",
            Self::Tabs => "browser_tabs",
            Self::NewTab => "browser_new_tab",
            Self::SwitchTab => "browser_switch_tab",
            Self::CloseTab => "browser_close_tab",
            Self::Resize => "browser_resize",
            Self::Console => "browser_console",
            Self::Network => "browser_network",
            Self::RecordStart => "browser_record_start",
            Self::RecordStop => "browser_record_stop",
        }
    }

    /// 该动作是否可能改变页面视觉状态（录屏期间据此决定是否抓取动作帧）。
    pub const fn is_mutating(self) -> bool {
        matches!(
            self,
            Self::Navigate
                | Self::Back
                | Self::Forward
                | Self::Reload
                | Self::Click
                | Self::Fill
                | Self::Type
                | Self::Press
                | Self::Hover
                | Self::Select
                | Self::Scroll
                | Self::Drag
                | Self::Evaluate
                | Self::NewTab
                | Self::SwitchTab
                | Self::Resize
        )
    }
}

/// 校验并归一化后的单次调用请求。
#[derive(Debug, Clone, PartialEq)]
pub struct ValidatedCall {
    /// 目标动作。
    pub action: Action,
    /// 扩展侧命令名（`browser_<action>`）。
    pub command: &'static str,
    /// 传给扩展的已归一化参数对象。
    pub args: Map<String, Value>,
    /// 调用方是否请求附带一张窗口截图。
    pub attach_screenshot: bool,
}

fn non_empty_str(obj: &Map<String, Value>, key: &str) -> Option<String> {
    obj.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn finite_f64(obj: &Map<String, Value>, key: &str) -> Result<Option<f64>, String> {
    let Some(val) = obj.get(key) else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    match val.as_f64() {
        Some(n) if n.is_finite() => Ok(Some(n)),
        _ => Err(format!("参数 `{key}` 必须是有限数字")),
    }
}

fn bounded_u64(
    obj: &Map<String, Value>,
    key: &str,
    min: u64,
    max: u64,
) -> Result<Option<u64>, String> {
    let Some(val) = obj.get(key) else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    let parsed = if let Some(u) = val.as_u64() {
        Some(u)
    } else if let Some(f) = val.as_f64() {
        (f.is_finite() && f >= 0.0 && f.fract() == 0.0).then_some(f as u64)
    } else {
        None
    };
    match parsed {
        Some(n) if (min..=max).contains(&n) => Ok(Some(n)),
        _ => Err(format!("参数 `{key}` 必须是 {min}..={max} 范围内的整数")),
    }
}

fn parse_tab_id_value(val: &Value) -> Result<String, String> {
    if let Some(u) = val.as_u64() {
        return Ok(format!("t{u}"));
    }
    let Some(raw) = val.as_str() else {
        return Err("参数 `tab_id` 必须是整数或 `t123` 形式字符串".into());
    };
    let trimmed = raw.trim();
    let digits = trimmed
        .strip_prefix('t')
        .or_else(|| trimmed.strip_prefix('T'))
        .unwrap_or(trimmed);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("非法标签页标识 `{trimmed}`，应为 `t123` 或正整数"));
    }
    Ok(format!("t{digits}"))
}

fn optional_tab_id(obj: &Map<String, Value>) -> Result<Option<String>, String> {
    let raw = obj.get("tab_id").or_else(|| obj.get("tab"));
    match raw {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.trim().is_empty() => Ok(None),
        Some(v) => parse_tab_id_value(v).map(Some),
    }
}

/// 校验导航 URL：仅允许 `http://`、`https://` 与 `about:blank`，拒绝危险协议。
pub fn validate_browser_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("参数 `url` 不能为空".into());
    }
    if trimmed.len() > 8192 {
        return Err("参数 `url` 过长（上限 8192 字符）".into());
    }
    if trimmed.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err("参数 `url` 包含非法控制字符".into());
    }
    if trimmed.eq_ignore_ascii_case("about:blank") {
        return Ok("about:blank".into());
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        let rest = if lower.starts_with("https://") {
            &trimmed[8..]
        } else {
            &trimmed[7..]
        };
        let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
        if host.is_empty() {
            return Err("参数 `url` 缺少主机名".into());
        }
        return Ok(trimmed.to_string());
    }
    Err("参数 `url` 仅允许 `http://`、`https://` 或 `about:blank`".into())
}

fn validate_modifiers(obj: &Map<String, Value>) -> Result<Option<Vec<String>>, String> {
    let Some(val) = obj.get("modifiers") else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    let Some(arr) = val.as_array() else {
        return Err("参数 `modifiers` 必须是字符串数组".into());
    };
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(s) = item.as_str() else {
            return Err("参数 `modifiers` 元素必须是字符串".into());
        };
        let canonical = match s.trim().to_ascii_lowercase().as_str() {
            "alt" | "option" => "Alt",
            "control" | "ctrl" => "Control",
            "meta" | "cmd" | "command" => "Meta",
            "shift" => "Shift",
            _ => {
                return Err(format!(
                    "不支持的修饰键 `{s}`，仅允许 Alt / Control / Meta / Shift"
                ));
            }
        };
        if !out.iter().any(|x| x == canonical) {
            out.push(canonical.to_string());
        }
    }
    Ok(Some(out))
}

fn validate_pointer_target(
    action_name: &str,
    src: &Map<String, Value>,
    out: &mut Map<String, Value>,
) -> Result<(), String> {
    if let Some(r) = non_empty_str(src, "ref") {
        out.insert("ref".into(), json!(r));
        return Ok(());
    }
    let x = finite_f64(src, "x")?;
    let y = finite_f64(src, "y")?;
    match (x, y) {
        (Some(xv), Some(yv)) if xv >= 0.0 && yv >= 0.0 => {
            out.insert("x".into(), json!(xv));
            out.insert("y".into(), json!(yv));
            Ok(())
        }
        (Some(_), Some(_)) => Err(format!("`{action_name}` 坐标 x/y 不能为负数")),
        _ => Err(format!(
            "`{action_name}` 必须提供 `ref` 或数值坐标 `x` 与 `y`"
        )),
    }
}

fn validate_wait_args(
    src: &Map<String, Value>,
    out: &mut Map<String, Value>,
) -> Result<(), String> {
    let mut has_condition = false;
    if let Some(sec) = finite_f64(src, "seconds")? {
        if !(0.0..=60.0).contains(&sec) {
            return Err("参数 `seconds` 必须在 0..=60 之间".into());
        }
        out.insert("seconds".into(), json!(sec));
        has_condition = true;
    }
    if let Some(ms) = bounded_u64(src, "ms", 0, MAX_WAIT_MS)? {
        out.insert("ms".into(), json!(ms));
        has_condition = true;
    }
    if let Some(txt) = non_empty_str(src, "text") {
        out.insert("text".into(), json!(txt));
        has_condition = true;
    }
    if let Some(gone) = non_empty_str(src, "text_gone").or_else(|| non_empty_str(src, "textGone")) {
        out.insert("text_gone".into(), json!(gone));
        has_condition = true;
    }
    if let Some(sel) = non_empty_str(src, "selector") {
        out.insert("selector".into(), json!(sel));
        has_condition = true;
    }
    if let Some(url) = non_empty_str(src, "url") {
        out.insert("url".into(), json!(url));
        has_condition = true;
    }
    if let Some(state) = non_empty_str(src, "load_state") {
        if !matches!(state.as_str(), "interactive" | "complete") {
            return Err("参数 `load_state` 仅支持 `interactive` 或 `complete`".into());
        }
        out.insert("load_state".into(), json!(state));
        has_condition = true;
    }
    if !has_condition {
        return Err(
            "`wait` 至少需提供一个条件：seconds / ms / text / text_gone / selector / url / load_state"
                .into(),
        );
    }
    if let Some(timeout_ms) = bounded_u64(src, "timeout_ms", 100, MAX_WAIT_MS)? {
        out.insert("timeout_ms".into(), json!(timeout_ms));
    } else if let Some(timeout_s) = finite_f64(src, "timeout")? {
        if !(0.1..=60.0).contains(&timeout_s) {
            return Err("参数 `timeout` 必须在 0.1..=60 秒之间".into());
        }
        out.insert("timeout_ms".into(), json!((timeout_s * 1000.0) as u64));
    }
    Ok(())
}

/// 校验工具原始参数并归一化为 [`ValidatedCall`]。
pub fn validate_and_normalize(arguments: &Value) -> Result<ValidatedCall, String> {
    let Some(src) = arguments.as_object() else {
        return Err("参数必须是 JSON 对象".into());
    };
    let raw_action = non_empty_str(src, "action")
        .ok_or_else(|| format!("缺少必填参数 `action`，可选值：{}", ALL_ACTIONS.join(", ")))?;
    let action = Action::parse(&raw_action).ok_or_else(|| {
        format!(
            "不支持的动作 `{raw_action}`，可选值：{}",
            ALL_ACTIONS.join(", ")
        )
    })?;

    let attach_screenshot = src
        .get("screenshot")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut out = Map::new();

    if let Some(tab_id) = optional_tab_id(src)? {
        out.insert("tab_id".into(), json!(tab_id));
    }

    match action {
        Action::Browsers | Action::Back | Action::Forward | Action::Tabs | Action::RecordStart => {}
        Action::UseBrowser => {
            let target = non_empty_str(src, "conn_id")
                .or_else(|| non_empty_str(src, "browser"))
                .ok_or_else(|| "`use_browser` 必须提供 `conn_id` 或 `browser`".to_string())?;
            out.insert("browser".into(), json!(target));
        }
        Action::Navigate => {
            let raw_url =
                non_empty_str(src, "url").ok_or_else(|| "`navigate` 必须提供 `url`".to_string())?;
            out.insert("url".into(), json!(validate_browser_url(&raw_url)?));
        }
        Action::Reload => {
            if let Some(b) = src
                .get("ignore_cache")
                .or_else(|| src.get("bypassCache"))
                .and_then(Value::as_bool)
            {
                out.insert("ignore_cache".into(), json!(b));
            }
        }
        Action::Snapshot => {
            if let Some(b) = src.get("interactive").and_then(Value::as_bool) {
                out.insert("interactive".into(), json!(b));
            }
            if let Some(r) = non_empty_str(src, "ref") {
                out.insert("ref".into(), json!(r));
            }
            let max_c = bounded_u64(src, "max_chars", MIN_SNAPSHOT_CHARS, MAX_SNAPSHOT_CHARS)?.or(
                bounded_u64(src, "maxChars", MIN_SNAPSHOT_CHARS, MAX_SNAPSHOT_CHARS)?,
            );
            if let Some(n) = max_c {
                out.insert("max_chars".into(), json!(n));
            }
        }
        Action::Screenshot => {
            if let Some(b) = src
                .get("full_page")
                .or_else(|| src.get("fullPage"))
                .and_then(Value::as_bool)
            {
                out.insert("full_page".into(), json!(b));
            }
            if let Some(r) = non_empty_str(src, "ref") {
                out.insert("ref".into(), json!(r));
            }
        }
        Action::Click => {
            validate_pointer_target("click", src, &mut out)?;
            if let Some(btn) = non_empty_str(src, "button") {
                if !matches!(btn.as_str(), "left" | "right" | "middle") {
                    return Err("参数 `button` 仅允许 `left` / `right` / `middle`".into());
                }
                out.insert("button".into(), json!(btn));
            }
            if let Some(dbl) = src.get("double").and_then(Value::as_bool) {
                out.insert("double".into(), json!(dbl));
            }
            if let Some(cnt) = bounded_u64(src, "click_count", 1, 3)? {
                out.insert("click_count".into(), json!(cnt));
            }
            if let Some(mods) = validate_modifiers(src)? {
                out.insert("modifiers".into(), json!(mods));
            }
        }
        Action::Fill => {
            let r =
                non_empty_str(src, "ref").ok_or_else(|| "`fill` 必须提供元素 `ref`".to_string())?;
            let val = src
                .get("value")
                .or_else(|| src.get("text"))
                .and_then(Value::as_str)
                .ok_or_else(|| "`fill` 必须提供字符串 `value`（或 `text`）".to_string())?;
            out.insert("ref".into(), json!(r));
            out.insert("value".into(), json!(val));
        }
        Action::Type => {
            let text = src
                .get("text")
                .and_then(Value::as_str)
                .ok_or_else(|| "`type` 必须提供字符串 `text`".to_string())?;
            let clear = src.get("clear").and_then(Value::as_bool).unwrap_or(false);
            let submit = src.get("submit").and_then(Value::as_bool).unwrap_or(false);
            if text.is_empty() && !clear && !submit {
                return Err("`type` 的 `text` 不能为空（除非设置 clear 或 submit）".into());
            }
            out.insert("text".into(), json!(text));
            if let Some(r) = non_empty_str(src, "ref") {
                out.insert("ref".into(), json!(r));
            }
            if clear {
                out.insert("clear".into(), json!(true));
            }
            if submit {
                out.insert("submit".into(), json!(true));
            }
            if let Some(slowly) = src.get("slowly").and_then(Value::as_bool) {
                out.insert("slowly".into(), json!(slowly));
            }
            if let Some(delay) = bounded_u64(src, "delay_ms", 0, 500)? {
                out.insert("delay_ms".into(), json!(delay));
            }
        }
        Action::Press => {
            let key = non_empty_str(src, "key")
                .ok_or_else(|| "`press` 必须提供按键 `key`".to_string())?;
            if key.len() > 64 {
                return Err("参数 `key` 过长（上限 64 字符）".into());
            }
            out.insert("key".into(), json!(key));
            if let Some(r) = non_empty_str(src, "ref") {
                out.insert("ref".into(), json!(r));
            }
            if let Some(mods) = validate_modifiers(src)? {
                out.insert("modifiers".into(), json!(mods));
            }
        }
        Action::Hover => {
            validate_pointer_target("hover", src, &mut out)?;
        }
        Action::Select => {
            let r = non_empty_str(src, "ref")
                .ok_or_else(|| "`select` 必须提供元素 `ref`".to_string())?;
            let mut vals = Vec::new();
            if let Some(arr) = src.get("values").and_then(Value::as_array) {
                for item in arr {
                    let Some(s) = item.as_str() else {
                        return Err("`select` 的 `values` 元素必须为字符串".into());
                    };
                    vals.push(s.to_string());
                }
            } else if let Some(single) = src.get("value").and_then(Value::as_str) {
                vals.push(single.to_string());
            }
            if vals.is_empty() {
                return Err("`select` 必须提供非空 `values` 数组或 `value` 字符串".into());
            }
            out.insert("ref".into(), json!(r));
            out.insert("values".into(), json!(vals));
        }
        Action::Scroll => {
            if let Some(r) = non_empty_str(src, "ref") {
                out.insert("ref".into(), json!(r));
            }
            if let Some(dir) = non_empty_str(src, "direction") {
                if !matches!(dir.as_str(), "up" | "down" | "left" | "right") {
                    return Err("参数 `direction` 仅允许 `up` / `down` / `left` / `right`".into());
                }
                out.insert("direction".into(), json!(dir));
            }
            if let Some(amt) = bounded_u64(src, "amount", 1, 20_000)? {
                out.insert("amount".into(), json!(amt));
            }
            if let Some(dx) = finite_f64(src, "delta_x")? {
                out.insert("delta_x".into(), json!(dx));
            }
            if let Some(dy) = finite_f64(src, "delta_y")? {
                out.insert("delta_y".into(), json!(dy));
            }
            if !out.contains_key("ref")
                && !out.contains_key("direction")
                && !out.contains_key("delta_x")
                && !out.contains_key("delta_y")
            {
                out.insert("direction".into(), json!("down"));
                out.insert("amount".into(), json!(500));
            }
        }
        Action::Drag => {
            let from_ref = non_empty_str(src, "from");
            let to_ref = non_empty_str(src, "to");
            if let (Some(f), Some(t)) = (from_ref, to_ref) {
                out.insert("from".into(), json!(f));
                out.insert("to".into(), json!(t));
            } else {
                let fx = finite_f64(src, "from_x")?;
                let fy = finite_f64(src, "from_y")?;
                let tx = finite_f64(src, "to_x")?;
                let ty = finite_f64(src, "to_y")?;
                match (fx, fy, tx, ty) {
                    (Some(a), Some(b), Some(c), Some(d))
                        if a >= 0.0 && b >= 0.0 && c >= 0.0 && d >= 0.0 =>
                    {
                        out.insert("from_x".into(), json!(a));
                        out.insert("from_y".into(), json!(b));
                        out.insert("to_x".into(), json!(c));
                        out.insert("to_y".into(), json!(d));
                    }
                    _ => {
                        return Err(
                            "`drag` 必须提供 `from` + `to` 引用，或非负坐标 `from_x/from_y/to_x/to_y`"
                                .into(),
                        );
                    }
                }
            }
        }
        Action::Evaluate => {
            let expr = non_empty_str(src, "expression")
                .or_else(|| non_empty_str(src, "script"))
                .ok_or_else(|| "`evaluate` 必须提供 `expression`（或 `script`）".to_string())?;
            if expr.len() > MAX_SCRIPT_BYTES {
                return Err(format!(
                    "`evaluate` 脚本过长（上限 {MAX_SCRIPT_BYTES} 字节）"
                ));
            }
            out.insert("expression".into(), json!(expr));
            if let Some(r) = non_empty_str(src, "ref") {
                out.insert("ref".into(), json!(r));
            }
        }
        Action::Wait => {
            validate_wait_args(src, &mut out)?;
        }
        Action::NewTab => {
            if let Some(raw_url) = non_empty_str(src, "url") {
                out.insert("url".into(), json!(validate_browser_url(&raw_url)?));
            }
            if let Some(active) = src
                .get("active")
                .or_else(|| src.get("front"))
                .and_then(Value::as_bool)
            {
                out.insert("active".into(), json!(active));
            }
        }
        Action::SwitchTab => {
            if !out.contains_key("tab_id") {
                return Err("`switch_tab` 必须提供 `tab_id`（或 `tab`）".into());
            }
            if let Some(focus) = src.get("focus").and_then(Value::as_bool) {
                out.insert("focus".into(), json!(focus));
            }
        }
        Action::CloseTab => {}
        Action::Resize => {
            let width = bounded_u64(src, "width", MIN_VIEWPORT_DIM, MAX_VIEWPORT_WIDTH)?
                .ok_or_else(|| {
                    format!(
                        "`resize` 必须提供 {MIN_VIEWPORT_DIM}..={MAX_VIEWPORT_WIDTH} 的整数 `width`"
                    )
                })?;
            let height = bounded_u64(src, "height", MIN_VIEWPORT_DIM, MAX_VIEWPORT_HEIGHT)?
                .ok_or_else(|| {
                    format!("`resize` 必须提供 {MIN_VIEWPORT_DIM}..={MAX_VIEWPORT_HEIGHT} 的整数 `height`")
                })?;
            out.insert("width".into(), json!(width));
            out.insert("height".into(), json!(height));
        }
        Action::Console => {
            if let Some(lv) = non_empty_str(src, "level") {
                let lower = lv.to_ascii_lowercase();
                if !matches!(
                    lower.as_str(),
                    "all" | "log" | "info" | "warn" | "error" | "debug" | "errors"
                ) {
                    return Err(
                        "参数 `level` 仅允许 all / log / info / warn / error / debug / errors"
                            .into(),
                    );
                }
                out.insert("level".into(), json!(lower));
            }
            if let Some(lim) = bounded_u64(src, "limit", 1, MAX_LOG_LIMIT)? {
                out.insert("limit".into(), json!(lim));
            }
            if let Some(clear) = src.get("clear").and_then(Value::as_bool) {
                out.insert("clear".into(), json!(clear));
            }
        }
        Action::Network => {
            if let Some(st) = bounded_u64(src, "status_min", 100, 599)? {
                out.insert("status_min".into(), json!(st));
            }
            if let Some(f) =
                non_empty_str(src, "url_contains").or_else(|| non_empty_str(src, "filter"))
            {
                out.insert("url_contains".into(), json!(f));
            }
            if let Some(failed) = src.get("failed_only").and_then(Value::as_bool) {
                out.insert("failed_only".into(), json!(failed));
            }
            if let Some(lim) = bounded_u64(src, "limit", 1, MAX_LOG_LIMIT)? {
                out.insert("limit".into(), json!(lim));
            }
            if let Some(clear) = src.get("clear").and_then(Value::as_bool) {
                out.insert("clear".into(), json!(clear));
            }
        }
        Action::RecordStop => {
            if let Some(fmt) = non_empty_str(src, "format") {
                let lower = fmt.to_ascii_lowercase();
                if !matches!(lower.as_str(), "mp4" | "gif") {
                    return Err("参数 `format` 仅允许 `mp4` 或 `gif`".into());
                }
                out.insert("format".into(), json!(lower));
            }
        }
    }

    Ok(ValidatedCall {
        action,
        command: action.extension_command(),
        args: out,
        attach_screenshot,
    })
}

/// 生成录屏帧底部动作条说明文字（绝不输出 `text`/`value`/`expression` 等可能含密文的内容）。
pub fn recording_label(frame_num: u32, action: Action, args: &Map<String, Value>) -> String {
    let mut s = format!("#{frame_num} {}", action.as_str());
    let detail = match action {
        Action::Navigate | Action::NewTab => non_empty_str(args, "url"),
        Action::Click | Action::Fill | Action::Hover | Action::Select | Action::Type => {
            non_empty_str(args, "ref")
        }
        Action::Press => non_empty_str(args, "key"),
        Action::Scroll => non_empty_str(args, "direction").or_else(|| non_empty_str(args, "ref")),
        Action::Drag => match (non_empty_str(args, "from"), non_empty_str(args, "to")) {
            (Some(f), Some(t)) => Some(format!("{f} -> {t}")),
            _ => None,
        },
        Action::Resize => match (
            args.get("width").and_then(Value::as_u64),
            args.get("height").and_then(Value::as_u64),
        ) {
            (Some(w), Some(h)) => Some(format!("{w}x{h}")),
            _ => None,
        },
        Action::SwitchTab => non_empty_str(args, "tab_id"),
        _ => None,
    };
    if let Some(d) = detail {
        s.push(' ');
        s.push_str(&d);
    }
    let clean: String = s
        .chars()
        .map(|c| {
            if c.is_ascii_graphic() || c == ' ' {
                c
            } else {
                '?'
            }
        })
        .take(96)
        .collect();
    clean
}
