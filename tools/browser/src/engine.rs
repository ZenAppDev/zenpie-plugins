//! `tools-browser` 核心执行引擎：会话隔离（`mem.chosen.*` / `mem.rec.*`）、自动选连、95s 中继调用、截图与录屏编排。

use serde_json::{Map, Value, json};
use zenpie_plugins_kit::{b64_encode, sha256_hex_prefix, str_of};

use crate::action::{Action, recording_label, validate_and_normalize};
use crate::media::{
    HARD_MAX_ENCODED_MEDIA_BYTES, MediaSettings, check_encoded_media_size, encode_gif, encode_mp4,
    process_screenshot, render_recording_frame,
};

/// 单次向扩展转发 RPC 的超时预算（95 秒，低于清单声明的 100 秒调用超时）。
pub const BROWSER_CALL_TIMEOUT_MS: u32 = 95_000;
/// 宿主媒体后处理 `_meta` 键名（与 `zenpie-gateway/src/gateway/media.rs` 保持一致）。
pub const META_MEDIA_BLOBS: &str = "zenpie/media_blobs";

/// `tools-browser` 运行期 I/O 抽象（Wasm 端映射到 ABI 1.2 `guest::v1_2::host`，原生单测可注入内存替身）。
pub trait BrowserIo {
    /// 列出调用方可见的在线浏览器扩展连接。
    fn browser_list(&self, scope: &Value) -> Result<Value, String>;
    /// 向指定连接转发 JSON 载荷并等待扩展返回 `result`。
    fn browser_call(
        &self,
        conn_id: &str,
        payload: &Value,
        timeout_ms: u32,
    ) -> Result<Value, String>;
    /// 调用宿主扩展部署/状态/打包控制能力。
    fn browser_ext_control(&self, cmd: &Value) -> Result<Value, String>;
    /// 读插件易失/隔离存储。
    fn storage_read(&self, key: &str) -> Option<Vec<u8>>;
    /// 写插件易失/隔离存储。
    fn storage_write(&self, key: &str, data: &[u8]) -> Result<(), String>;
    /// 删除插件存储键。
    fn storage_delete(&self, key: &str);
}

/// 在线浏览器扩展连接描述（对应 `browser_list` 返回元素）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserConnection {
    pub conn_id: String,
    pub agent: String,
    pub version: String,
    pub own: bool,
    pub since_ms: u64,
}

impl BrowserConnection {
    /// 从 User-Agent 提取简洁浏览器名称。
    pub fn short_name(&self) -> String {
        for (token, name) in [
            ("Edg/", "Edge"),
            ("OPR/", "Opera"),
            ("Vivaldi/", "Vivaldi"),
            ("YaBrowser/", "Yandex"),
            ("Firefox/", "Firefox"),
            ("Chrome/", "Chrome"),
        ] {
            if let Some(pos) = self.agent.find(token) {
                let tail = &self.agent[pos + token.len()..];
                let major = tail.split(['.', ' ', ';']).next().unwrap_or_default();
                if !major.is_empty() {
                    return format!("{name} {major}");
                }
                return name.to_string();
            }
        }
        if self.agent.trim().is_empty() {
            "Browser".into()
        } else {
            self.agent.chars().take(32).collect()
        }
    }
}

/// 解析 `browser_list` 返回的 JSON 连接数组（兼容直接数组或 `{"connections": [...]}`）。
pub fn parse_connections(raw: &Value) -> Vec<BrowserConnection> {
    let list = raw
        .as_array()
        .or_else(|| raw.get("connections").and_then(Value::as_array));
    let Some(arr) = list else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|item| {
            let conn_id = str_of(item, "conn_id").trim();
            if conn_id.is_empty() {
                return None;
            }
            Some(BrowserConnection {
                conn_id: conn_id.to_string(),
                agent: str_of(item, "agent").to_string(),
                version: str_of(item, "version").to_string(),
                own: item.get("own").and_then(Value::as_bool).unwrap_or(false),
                since_ms: item.get("since_ms").and_then(Value::as_u64).unwrap_or(0),
            })
        })
        .collect()
}

/// 无碰撞确定性会话隔离标识（绑定 `caller_key_id` 与 `browser_session` / `agent`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionScope {
    /// 32 位十六进制短哈希（仅 `[0-9a-f]`，严格满足存储键字符集）。
    pub hash: String,
    /// 发给扩展的标签组隔离会话 ID。
    pub ext_session: String,
    /// 发给宿主 `browser_list` 的权限作用域对象。
    pub list_scope: Value,
}

impl SessionScope {
    /// 从 MCP `ctx` 构造会话隔离作用域。
    pub fn from_ctx(ctx: &Value) -> Self {
        let caller_key = ctx
            .get("caller_key_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let browser_session = ctx
            .get("browser_session")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let agent = ctx
            .get("agent")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let key_part = caller_key.unwrap_or("local");
        let (kind_part, sess_part) = match (browser_session, agent) {
            (Some(bs), _) => ("bs", bs),
            (None, Some(ag)) => ("ag", ag),
            (None, None) => ("default", ""),
        };
        let canonical = format!(
            "{}:{key_part}|{}:{kind_part}|{}:{sess_part}",
            key_part.len(),
            kind_part.len(),
            sess_part.len()
        );
        let hash = sha256_hex_prefix(&canonical);
        let ext_session = format!("s_{hash}");
        let list_scope = json!({
            "caller_key_id": caller_key,
            "agent": agent,
            "browser_session": browser_session,
        });
        Self {
            hash,
            ext_session,
            list_scope,
        }
    }

    /// 本会话选择的浏览器连接 ID 存储键：`mem.chosen.<hash>`。
    pub fn chosen_key(&self) -> String {
        format!("mem.chosen.{}", self.hash)
    }

    /// 本会话录屏元数据存储键：`mem.rec.<hash>.meta`。
    pub fn rec_meta_key(&self) -> String {
        format!("mem.rec.{}.meta", self.hash)
    }

    /// 本会话第 `idx` 帧录屏图像存储键：`mem.rec.<hash>.f.<idx>`。
    pub fn rec_frame_key(&self, idx: u32) -> String {
        format!("mem.rec.{}.f.{idx}", self.hash)
    }
}

#[derive(Debug, Clone)]
struct RecordingMeta {
    active: bool,
    started_unix_secs: u64,
    frame_count: u32,
    total_bytes: u64,
    full: bool,
    max_frames: u32,
    max_bytes: u64,
}

impl RecordingMeta {
    fn to_bytes(&self) -> Vec<u8> {
        serde_json::to_vec(&json!({
            "active": self.active,
            "started_unix_secs": self.started_unix_secs,
            "frame_count": self.frame_count,
            "total_bytes": self.total_bytes,
            "full": self.full,
            "max_frames": self.max_frames,
            "max_bytes": self.max_bytes,
        }))
        .unwrap_or_default()
    }

    fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let v: Value = serde_json::from_slice(bytes).ok()?;
        let active = v.get("active").and_then(Value::as_bool).unwrap_or(false);
        if !active {
            return None;
        }
        Some(Self {
            active,
            started_unix_secs: v
                .get("started_unix_secs")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            frame_count: v.get("frame_count").and_then(Value::as_u64).unwrap_or(0) as u32,
            total_bytes: v.get("total_bytes").and_then(Value::as_u64).unwrap_or(0),
            full: v.get("full").and_then(Value::as_bool).unwrap_or(false),
            max_frames: v.get("max_frames").and_then(Value::as_u64).unwrap_or(60) as u32,
            max_bytes: v
                .get("max_bytes")
                .and_then(Value::as_u64)
                .unwrap_or(8 * 1024 * 1024),
        })
    }
}

fn read_chosen(io: &dyn BrowserIo, scope: &SessionScope) -> Option<String> {
    let raw = io.storage_read(&scope.chosen_key())?;
    let s = String::from_utf8(raw).ok()?;
    let trimmed = s.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn write_chosen(io: &dyn BrowserIo, scope: &SessionScope, conn_id: &str) -> Result<(), String> {
    io.storage_write(&scope.chosen_key(), conn_id.as_bytes())
}

fn read_recording_meta(io: &dyn BrowserIo, scope: &SessionScope) -> Option<RecordingMeta> {
    let raw = io.storage_read(&scope.rec_meta_key())?;
    RecordingMeta::from_bytes(&raw)
}

fn clear_recording(io: &dyn BrowserIo, scope: &SessionScope) {
    if let Some(meta) = read_recording_meta(io, scope) {
        for idx in 0..meta.frame_count {
            io.storage_delete(&scope.rec_frame_key(idx));
        }
    }
    io.storage_delete(&scope.rec_meta_key());
}

fn mcp_result(text: String, is_error: bool, meta: Option<Value>) -> Value {
    let mut out = json!({
        "content": [{"type": "text", "text": text}],
        "isError": is_error,
    });
    if let Some(m) = meta {
        out["_meta"] = m;
    }
    out
}

fn mcp_err(msg: impl Into<String>) -> Value {
    mcp_result(msg.into(), true, None)
}

/// 自动选择当前会话对应的在线浏览器连接：
/// 1. 优先使用该会话在 `mem.chosen.<hash>` 中记录且仍在线的连接；
/// 2. 否则自动选择最新上线（`since_ms` 最大，其次列表末尾）的可见连接。
pub fn select_connection(
    io: &dyn BrowserIo,
    scope: &SessionScope,
) -> Result<(BrowserConnection, Vec<BrowserConnection>), String> {
    let raw = io.browser_list(&scope.list_scope)?;
    let conns = parse_connections(&raw);
    if conns.is_empty() {
        return Err(
            "当前没有已连接的浏览器扩展，请先在插件设置页部署或下载扩展并在浏览器中加载。".into(),
        );
    }
    if let Some(chosen_id) = read_chosen(io, scope)
        && let Some(found) = conns.iter().find(|c| c.conn_id == chosen_id)
    {
        return Ok((found.clone(), conns));
    }
    let best = conns
        .iter()
        .enumerate()
        .max_by_key(|(idx, c)| (c.since_ms, *idx))
        .map(|(_, c)| c.clone())
        .ok_or_else(|| "无可用浏览器连接".to_string())?;
    Ok((best, conns))
}

fn handle_browsers(io: &dyn BrowserIo, scope: &SessionScope) -> Value {
    let raw = match io.browser_list(&scope.list_scope) {
        Ok(v) => v,
        Err(e) => return mcp_err(format!("查询在线浏览器连接失败：{e}")),
    };
    let conns = parse_connections(&raw);
    let chosen = read_chosen(io, scope);
    if conns.is_empty() {
        return mcp_result(
            "当前无在线浏览器扩展连接。请在 ZenPie 插件页部署扩展或下载 ZIP 并在浏览器中加载。"
                .into(),
            false,
            None,
        );
    }
    let active_id = chosen
        .as_deref()
        .filter(|id| conns.iter().any(|c| c.conn_id == *id))
        .or_else(|| {
            conns
                .iter()
                .enumerate()
                .max_by_key(|(idx, c)| (c.since_ms, *idx))
                .map(|(_, c)| c.conn_id.as_str())
        })
        .unwrap_or_default();

    let items: Vec<Value> = conns
        .iter()
        .map(|c| {
            json!({
                "conn_id": c.conn_id,
                "name": c.short_name(),
                "agent": c.agent,
                "version": c.version,
                "own": c.own,
                "since_ms": c.since_ms,
                "selected": c.conn_id == active_id,
            })
        })
        .collect();
    let text = serde_json::to_string_pretty(&json!({
        "active_conn_id": active_id,
        "browsers": items,
    }))
    .unwrap_or_default();
    mcp_result(text, false, None)
}

fn handle_use_browser(io: &dyn BrowserIo, scope: &SessionScope, target: &str) -> Value {
    let raw = match io.browser_list(&scope.list_scope) {
        Ok(v) => v,
        Err(e) => return mcp_err(format!("查询在线浏览器连接失败：{e}")),
    };
    let conns = parse_connections(&raw);
    if conns.is_empty() {
        return mcp_err("当前没有已连接的浏览器扩展，无法切换目标浏览器。");
    }
    let needle = target.trim().to_ascii_lowercase();
    let exact = conns
        .iter()
        .find(|c| c.conn_id.eq_ignore_ascii_case(&needle));
    let matched = if let Some(c) = exact {
        c
    } else {
        let candidates: Vec<&BrowserConnection> = conns
            .iter()
            .filter(|c| {
                c.short_name().to_ascii_lowercase().contains(&needle)
                    || c.agent.to_ascii_lowercase().contains(&needle)
            })
            .collect();
        match candidates.len() {
            0 => {
                return mcp_err(format!(
                    "未找到匹配的浏览器 `{target}`，请先执行 action=\"browsers\" 查看在线列表。"
                ));
            }
            1 => candidates[0],
            n => {
                return mcp_err(format!(
                    "共有 {n} 个浏览器匹配 `{target}`，请改用精确 conn_id（如 b1）指定。"
                ));
            }
        }
    };

    if let Err(e) = write_chosen(io, scope, &matched.conn_id) {
        return mcp_err(format!("保存会话浏览器选择失败：{e}"));
    }
    mcp_result(
        format!(
            "当前会话已切换至浏览器 {}（{}，扩展 v{}）。",
            matched.conn_id,
            matched.short_name(),
            matched.version
        ),
        false,
        None,
    )
}

fn append_recording_frame(
    io: &dyn BrowserIo,
    scope: &SessionScope,
    media: &MediaSettings,
    action: Action,
    args: &Map<String, Value>,
    raw_b64: &str,
) {
    let Some(mut meta) = read_recording_meta(io, scope) else {
        return;
    };
    if meta.full || meta.frame_count >= meta.max_frames || meta.total_bytes >= meta.max_bytes {
        if !meta.full {
            meta.full = true;
            let _ = io.storage_write(&scope.rec_meta_key(), &meta.to_bytes());
        }
        return;
    }
    let label = recording_label(meta.frame_count + 1, action, args);
    let Ok(frame_jpeg) = render_recording_frame(raw_b64, &label, media.recording_max_side) else {
        return;
    };
    let next_total = meta.total_bytes.saturating_add(frame_jpeg.len() as u64);
    if next_total > meta.max_bytes {
        meta.full = true;
        let _ = io.storage_write(&scope.rec_meta_key(), &meta.to_bytes());
        return;
    }
    let idx = meta.frame_count;
    if io
        .storage_write(&scope.rec_frame_key(idx), &frame_jpeg)
        .is_ok()
    {
        meta.frame_count += 1;
        meta.total_bytes = next_total;
        if meta.frame_count >= meta.max_frames {
            meta.full = true;
        }
        let _ = io.storage_write(&scope.rec_meta_key(), &meta.to_bytes());
    }
}

fn handle_record_start(
    io: &dyn BrowserIo,
    scope: &SessionScope,
    ctx: &Value,
    media: &MediaSettings,
) -> Value {
    clear_recording(io, scope);
    let now_secs = ctx
        .get("now_unix_secs")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let meta = RecordingMeta {
        active: true,
        started_unix_secs: now_secs,
        frame_count: 0,
        total_bytes: 0,
        full: false,
        max_frames: media.recording_max_frames,
        max_bytes: media.recording_max_bytes,
    };
    if let Err(e) = io.storage_write(&scope.rec_meta_key(), &meta.to_bytes()) {
        return mcp_err(format!("启动录屏状态失败：{e}"));
    }

    // 若当前已有在线连接，通知扩展标记录屏并尝试采集首帧。
    if let Ok((conn, _)) = select_connection(io, scope) {
        let payload = json!({
            "action": Action::RecordStart.extension_command(),
            "session": scope.ext_session,
            "args": {"capture_initial": true},
        });
        if let Ok(res) = io.browser_call(&conn.conn_id, &payload, BROWSER_CALL_TIMEOUT_MS)
            && let Some(frame_b64) = res
                .get("recording_frame_b64")
                .or_else(|| res.get("image_b64"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        {
            append_recording_frame(
                io,
                scope,
                media,
                Action::RecordStart,
                &Map::new(),
                frame_b64,
            );
        }
    }

    mcp_result(
        format!(
            "录屏已开始（最长边 ≤{}px，上限 {} 帧 / {} MiB）。后续每个页面变更操作都会自动记录带动作条的帧，调用 record_stop 可导出 MP4 或 GIF。",
            media.recording_max_side,
            media.recording_max_frames,
            media.recording_max_bytes / (1024 * 1024)
        ),
        false,
        None,
    )
}

fn handle_record_stop(
    io: &dyn BrowserIo,
    scope: &SessionScope,
    args: &Map<String, Value>,
    media: &MediaSettings,
) -> Value {
    let Some(meta) = read_recording_meta(io, scope) else {
        return mcp_err("当前会话未在录屏中，请先调用 action=\"record_start\"。");
    };
    let mut frames = Vec::with_capacity(meta.frame_count as usize);
    for idx in 0..meta.frame_count {
        if let Some(bytes) = io.storage_read(&scope.rec_frame_key(idx))
            && !bytes.is_empty()
        {
            frames.push(bytes);
        }
    }
    clear_recording(io, scope);

    // 同步通知扩展清理录屏标记（忽略断连错误）。
    if let Ok((conn, _)) = select_connection(io, scope) {
        let payload = json!({
            "action": Action::RecordStop.extension_command(),
            "session": scope.ext_session,
            "args": {},
        });
        let _ = io.browser_call(&conn.conn_id, &payload, 5_000);
    }

    if frames.is_empty() {
        return mcp_err(
            "录屏已停止，但未捕获到任何画面帧（请在 record_start 后执行至少一次页面操作）。",
        );
    }

    let format = args
        .get("format")
        .and_then(Value::as_str)
        .unwrap_or(&media.default_format);
    let (encoded, mime_type, label) = match format {
        "gif" => match encode_gif(&frames, 100) {
            Ok(bytes) => (bytes, "image/gif", "GIF"),
            Err(e) => return mcp_err(format!("GIF 编码失败：{e}")),
        },
        _ => match encode_mp4(&frames, 1000) {
            Ok(bytes) => (bytes, "video/mp4", "MP4 (H.264)"),
            Err(e) => return mcp_err(format!("MP4 编码失败：{e}")),
        },
    };

    finalize_recording_blob(
        &encoded,
        mime_type,
        label,
        frames.len(),
        meta.full,
        meta.max_frames,
        HARD_MAX_ENCODED_MEDIA_BYTES,
    )
}

/// 在写入 `media_blobs` 前再次核验编码产物字节上限并封装 MCP 响应；超限时返回明确 `mcp_err` 而不触发陷阱。
pub(crate) fn finalize_recording_blob(
    encoded: &[u8],
    mime_type: &str,
    label: &str,
    frame_count: usize,
    reached_limit: bool,
    max_frames: u32,
    max_encoded_bytes: usize,
) -> Value {
    if let Err(e) = check_encoded_media_size(encoded, max_encoded_bytes, label) {
        return mcp_err(e);
    }
    let kb = encoded.len().div_ceil(1024);
    let mut summary = format!(
        "录屏完成：共 {frame_count} 帧，已编码为 {label}（{kb} KB），文件已保存至临时签名链接（inline=false）。"
    );
    if reached_limit {
        summary.push_str(&format!(
            "（已达到上限 {max_frames} 帧或缓存上限，后续帧已自动略过。）"
        ));
    }

    let blob_meta = json!({
        META_MEDIA_BLOBS: [{
            "data_b64": b64_encode(encoded),
            "mime_type": mime_type,
            "inline": false,
        }]
    });
    mcp_result(summary, false, Some(blob_meta))
}

fn extract_image_b64(res: &Value) -> Option<&str> {
    res.get("image_b64")
        .or_else(|| res.get("data_b64"))
        .or_else(|| res.get("screenshot_b64"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn strip_binary_fields(res: &Value) -> Value {
    let Some(obj) = res.as_object() else {
        return res.clone();
    };
    let mut clean = Map::new();
    for (k, v) in obj {
        if matches!(
            k.as_str(),
            "image_b64" | "data_b64" | "screenshot_b64" | "recording_frame_b64"
        ) {
            continue;
        }
        clean.insert(k.clone(), v.clone());
    }
    Value::Object(clean)
}

/// 执行单次 `browser` MCP 工具调用。
pub fn execute_browser_tool(
    io: &dyn BrowserIo,
    arguments: &Value,
    ctx: &Value,
    settings: &Value,
) -> Value {
    let validated = match validate_and_normalize(arguments) {
        Ok(v) => v,
        Err(e) => return mcp_err(format!("参数校验失败：{e}")),
    };
    let scope = SessionScope::from_ctx(ctx);
    let media = MediaSettings::from_settings(settings);

    match validated.action {
        Action::Browsers => return handle_browsers(io, &scope),
        Action::UseBrowser => {
            let target = validated
                .args
                .get("browser")
                .and_then(Value::as_str)
                .unwrap_or_default();
            return handle_use_browser(io, &scope, target);
        }
        Action::RecordStart => return handle_record_start(io, &scope, ctx, &media),
        Action::RecordStop => return handle_record_stop(io, &scope, &validated.args, &media),
        _ => {}
    }

    let (conn, _) = match select_connection(io, &scope) {
        Ok(pair) => pair,
        Err(e) => return mcp_err(e),
    };

    let recording_active = read_recording_meta(io, &scope).is_some();
    let mut forward_args = validated.args.clone();
    if recording_active && validated.action.is_mutating() {
        forward_args.insert("capture_frame".into(), json!(true));
    }

    let payload = json!({
        "action": validated.command,
        "session": scope.ext_session,
        "args": forward_args,
    });

    let res = match io.browser_call(&conn.conn_id, &payload, BROWSER_CALL_TIMEOUT_MS) {
        Ok(v) => v,
        Err(e) => {
            return mcp_err(format!(
                "浏览器执行 `{}` 失败：{e}",
                validated.action.as_str()
            ));
        }
    };

    // 录屏帧处理：优先消费扩展随包返回的帧，否则回退发起一次轻量截图。
    if recording_active && validated.action.is_mutating() {
        if let Some(frame_b64) = res
            .get("recording_frame_b64")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            append_recording_frame(
                io,
                &scope,
                &media,
                validated.action,
                &validated.args,
                frame_b64,
            );
        } else {
            let shot_payload = json!({
                "action": Action::Screenshot.extension_command(),
                "session": scope.ext_session,
                "args": {},
            });
            if let Ok(shot_res) =
                io.browser_call(&conn.conn_id, &shot_payload, BROWSER_CALL_TIMEOUT_MS)
                && let Some(frame_b64) = extract_image_b64(&shot_res)
            {
                append_recording_frame(
                    io,
                    &scope,
                    &media,
                    validated.action,
                    &validated.args,
                    frame_b64,
                );
            }
        }
    }

    // 显式 screenshot 动作：缩放至最长边 <= screenshot_max_side (默认 1024) JPEG 并经 media_blobs 交付。
    if validated.action == Action::Screenshot {
        let Some(raw_b64) = extract_image_b64(&res) else {
            return mcp_err("浏览器扩展未返回截图数据（缺少 image_b64）。");
        };
        let processed = match process_screenshot(
            raw_b64,
            media.screenshot_max_side,
            media.screenshot_quality,
        ) {
            Ok(img) => img,
            Err(e) => return mcp_err(format!("截图转码失败：{e}")),
        };
        let meta = json!({
            META_MEDIA_BLOBS: [{
                "data_b64": b64_encode(&processed.jpeg_bytes),
                "mime_type": "image/jpeg",
                "inline": true,
            }]
        });
        let tab = str_of(&res, "tab_id");
        let title = str_of(&res, "title");
        let url = str_of(&res, "url");
        let summary = format!(
            "已截取页面图像（{}×{} JPEG，{} KB，连接 {}，标签 {tab}：{title} {url}）。",
            processed.width,
            processed.height,
            processed.jpeg_bytes.len().div_ceil(1024),
            conn.conn_id
        );
        return mcp_result(summary, false, Some(meta));
    }

    // 可选附带截图（参数 `screenshot: true`）。
    let mut result_meta = None;
    if validated.attach_screenshot {
        let shot_payload = json!({
            "action": Action::Screenshot.extension_command(),
            "session": scope.ext_session,
            "args": {},
        });
        if let Ok(shot_res) = io.browser_call(&conn.conn_id, &shot_payload, BROWSER_CALL_TIMEOUT_MS)
            && let Some(raw_b64) = extract_image_b64(&shot_res)
            && let Ok(processed) =
                process_screenshot(raw_b64, media.screenshot_max_side, media.screenshot_quality)
        {
            result_meta = Some(json!({
                META_MEDIA_BLOBS: [{
                    "data_b64": b64_encode(&processed.jpeg_bytes),
                    "mime_type": "image/jpeg",
                    "inline": true,
                }]
            }));
        }
    }

    let cleaned = strip_binary_fields(&res);
    let text = if validated.action == Action::Snapshot
        && let Some(snap) = cleaned.get("snapshot").and_then(Value::as_str)
    {
        let tab = str_of(&cleaned, "tab_id");
        let title = str_of(&cleaned, "title");
        let url = str_of(&cleaned, "url");
        let refs_count = cleaned
            .get("refs_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        format!("Tab {tab}: {title} — {url}\n{refs_count} refs\n\n{snap}")
    } else {
        serde_json::to_string_pretty(&cleaned).unwrap_or_else(|_| cleaned.to_string())
    };
    mcp_result(text, false, result_meta)
}
