//! ChatGPT Codex 路径路由、请求头构造、`/v1/responses` 载荷规整与非流式 SSE 终态聚合。

use serde_json::{Map, Value};
use zenpie_plugin::PluginError;
use zenpie_plugins_kit::provider::key_outcome_with_default_retry;
use zenpie_plugins_kit::{
    STRIPPED_HEADERS, header, header_value, sha256_digest, sha256_hex, uuid_v4_from_seed,
    without_headers,
};

pub use zenpie_plugins_kit::provider::is_post_only as is_allowed_inference_method;

use crate::tool_compat::{
    ensure_cached_web_search, is_responses_lite, normalize_input_audio, normalize_tool_strict,
    sanitize_tool_names_with_map,
};
use crate::{
    DEFAULT_CLIENT_VERSION, DEFAULT_ORIGINATOR, RATE_LIMIT_RETRY_MS, RESPONSES_COMPACT_PATH,
    RESPONSES_PATH,
};

const DEFAULT_INSTRUCTIONS: &str = "You are a helpful coding assistant.";
/// 孤儿工具输出转为文本时的最大字节数。
const MAX_ORPHAN_OUTPUT_BYTES: usize = 16_000;

/// Codex 后端不支持且会触发 HTTP 400 的请求顶层字段。
const UNSUPPORTED_FIELDS: &[&str] = &[
    "max_output_tokens",
    "max_tokens",
    "max_completion_tokens",
    "temperature",
    "top_p",
    "previous_response_id",
    "truncation",
    "metadata",
    "user",
    "safety_identifier",
    "prompt_cache_retention",
    "prompt_cache_options",
    "context_management",
    "session_id",
    "conversation_id",
];

/// 发往 Codex 后端前额外需要覆盖/剥离的请求头（`session-id`/`thread-id` 仅在生成或携带新缓存键时覆盖）。
const CODEX_OVERRIDDEN_HEADERS: &[&str] = &[
    "chatgpt-account-id",
    "openai-beta",
    "originator",
    "user-agent",
    "version",
    "session_id",
    "conversation_id",
    "x-codex-routing-hint",
    "x-codex-turn-state",
    "accept",
    "content-type",
];

/// 构造 Codex CLI 风格 `User-Agent`（避免最新模型返回 404 Model not found）。
pub fn codex_user_agent(client_version: &str) -> String {
    let ver = client_version.trim();
    let ver = if ver.is_empty() {
        DEFAULT_CLIENT_VERSION
    } else {
        ver
    };
    format!("{DEFAULT_ORIGINATOR}/{ver} (Linux; x86_64) Terminal")
}

/// 网关路径 → ChatGPT Codex 后端上游 URL。
pub fn upstream_url(codex_base: &str, gateway_path: &str) -> Option<String> {
    if gateway_path.contains('#') || gateway_path.contains('?') {
        return None;
    }
    let base = codex_base.trim_end_matches('/');
    match gateway_path {
        RESPONSES_PATH | "/responses" => Some(format!("{base}/responses")),
        RESPONSES_COMPACT_PATH | "/responses/compact" => Some(format!("{base}/responses/compact")),
        _ => None,
    }
}

/// 组装发往 ChatGPT Codex 后端的完整上下文参数。
#[derive(Debug, Clone, Copy)]
pub struct CodexHeaderCtx<'a> {
    pub access_token: &'a str,
    pub account_id: Option<&'a str>,
    pub client_version: &'a str,
    pub expect_sse: bool,
    pub prompt_cache_key: Option<&'a str>,
    pub model: Option<&'a str>,
    pub service_tier: Option<&'a str>,
    pub turn_state: Option<&'a str>,
    pub cookie_header: Option<&'a str>,
}

/// 检查并保留 Codex 官方客户端成对的 `originator` 与 `User-Agent`，同时将 UA 中的版本号升级为 `ver`。
fn keep_codex_client(
    originator: Option<&str>,
    ua: Option<&str>,
    ver: &str,
) -> Option<(String, String)> {
    let o = originator?.trim();
    if !o.to_ascii_lowercase().starts_with("codex") {
        return None;
    }
    let ua = ua?;
    let prefix = format!("{o}/");
    let rest = ua.strip_prefix(&prefix)?;
    // 校验前缀紧跟 semver（digits.digits.digits，允许附带 -prerelease 直到首个空格）
    let mut parts = rest.splitn(2, ' ');
    let ver_token = parts.next()?;
    let core_ver = ver_token.split('-').next().unwrap_or(ver_token);
    let mut segs = core_ver.split('.');
    let valid_semver = segs
        .next()
        .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        && segs
            .next()
            .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        && segs
            .next()
            .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        && segs.next().is_none();
    if !valid_semver {
        return None;
    }
    let tail = &rest[ver_token.len()..];
    Some((o.to_string(), format!("{o}/{ver}{tail}")))
}

/// 组装发往 ChatGPT Codex 后端的鉴权、版本、缓存会话、路由提示与粘性状态请求头。
pub fn auth_headers_with_context(client_headers: &Value, ctx: &CodexHeaderCtx<'_>) -> Vec<Value> {
    let caller_ua = header_value(client_headers, "user-agent");
    let caller_originator = header_value(client_headers, "originator");
    let is_guardian_reviewer = header_value(client_headers, "x-codex-guardian")
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("reviewer"));

    let stripped = without_headers(client_headers, STRIPPED_HEADERS);
    let mut headers = without_headers(&Value::Array(stripped), CODEX_OVERRIDDEN_HEADERS);
    headers.push(header(
        "authorization",
        &format!("Bearer {}", ctx.access_token),
    ));
    if let Some(aid) = ctx.account_id.map(str::trim).filter(|s| !s.is_empty()) {
        headers.push(header("chatgpt-account-id", aid));
    }
    let ver = ctx.client_version.trim();
    let ver = if ver.is_empty() {
        DEFAULT_CLIENT_VERSION
    } else {
        ver
    };
    let (originator, ua) =
        keep_codex_client(caller_originator.as_deref(), caller_ua.as_deref(), ver)
            .unwrap_or_else(|| (DEFAULT_ORIGINATOR.to_string(), codex_user_agent(ver)));
    headers.push(header("originator", &originator));
    headers.push(header("user-agent", &ua));
    headers.push(header("version", ver));
    headers.push(header("openai-beta", "responses=experimental"));
    if let Some(key) = ctx
        .prompt_cache_key
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        headers = without_headers(&Value::Array(headers), &["session-id", "thread-id"]);
        headers.push(header("session-id", key));
        headers.push(header("thread-id", key));
    }
    if !is_guardian_reviewer && let Some(model) = ctx.model.map(str::trim).filter(|s| !s.is_empty())
    {
        let hint = match ctx.service_tier.map(str::trim).filter(|s| !s.is_empty()) {
            Some(tier) => format!("model={model};tier={tier}"),
            None => format!("model={model}"),
        };
        if hint.bytes().all(|b| (0x20..=0x7e).contains(&b)) {
            headers.push(header("x-codex-routing-hint", &hint));
        }
    }
    if let Some(ts) = ctx.turn_state.map(str::trim).filter(|s| !s.is_empty()) {
        headers.push(header("x-codex-turn-state", ts));
    }
    if let Some(cookie) = ctx.cookie_header.map(str::trim).filter(|s| !s.is_empty()) {
        headers.push(header("cookie", cookie));
    }
    headers.push(header("content-type", "application/json"));
    headers.push(header(
        "accept",
        if ctx.expect_sse {
            "text/event-stream"
        } else {
            "application/json"
        },
    ));
    headers
}

/// 组装发往 ChatGPT Codex 后端的鉴权与协议请求头（默认版本便捷入口）。
pub fn auth_headers(
    client_headers: &Value,
    access_token: &str,
    account_id: Option<&str>,
    expect_sse: bool,
) -> Vec<Value> {
    auth_headers_with_context(
        client_headers,
        &CodexHeaderCtx {
            access_token,
            account_id,
            client_version: DEFAULT_CLIENT_VERSION,
            expect_sse,
            prompt_cache_key: None,
            model: None,
            service_tier: None,
            turn_state: None,
            cookie_header: None,
        },
    )
}

/// 构造 `/models` 查询请求头（携带 `version` 头）。
pub fn metadata_headers(
    access_token: &str,
    account_id: Option<&str>,
    client_version: &str,
) -> Vec<Value> {
    let ver = client_version.trim();
    let ver = if ver.is_empty() {
        DEFAULT_CLIENT_VERSION
    } else {
        ver
    };
    let mut headers = usage_headers(access_token, account_id, ver);
    headers.push(header("version", ver));
    headers
}

/// 构造 `/wham/usage` 等账号查询请求头（对齐 `codex-rs`：不携带 `version` 头）。
pub fn usage_headers(
    access_token: &str,
    account_id: Option<&str>,
    client_version: &str,
) -> Vec<Value> {
    let ver = client_version.trim();
    let ver = if ver.is_empty() {
        DEFAULT_CLIENT_VERSION
    } else {
        ver
    };
    let mut headers = vec![
        header("accept", "application/json"),
        header("authorization", &format!("Bearer {access_token}")),
        header("originator", DEFAULT_ORIGINATOR),
        header("user-agent", &codex_user_agent(ver)),
    ];
    if let Some(aid) = account_id.map(str::trim).filter(|s| !s.is_empty()) {
        headers.push(header("chatgpt-account-id", aid));
    }
    headers
}

/// 构造设备码授权控制面请求头（携带 Codex `User-Agent` / `version` / `originator`）。
pub fn device_auth_headers(client_version: &str) -> Vec<Value> {
    let ver = client_version.trim();
    let ver = if ver.is_empty() {
        DEFAULT_CLIENT_VERSION
    } else {
        ver
    };
    vec![
        header("originator", DEFAULT_ORIGINATOR),
        header("user-agent", &codex_user_agent(ver)),
        header("version", ver),
    ]
}

/// 上游状态码 → KeyPool 回报 `(outcome, retry_after_ms)`。
///
/// 403 常见于 Cloudflare/WAF 临时风控，按 `transient-error` 处理以免永久毒化 KeyPool 槽位。
pub fn key_outcome(status: u16, retry_after_ms: Option<u64>) -> (&'static str, Option<u64>) {
    if status == 403 {
        return ("transient-error", None);
    }
    key_outcome_with_default_retry(status, retry_after_ms, RATE_LIMIT_RETRY_MS)
}

/// 规整后的 `/v1/responses`（或 `/compact`）请求载荷及客户端流式/缓存元信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedRequest {
    /// 序列化后的请求体 JSON 字节。
    pub body: Vec<u8>,
    /// 客户端原始请求是否希望接收 SSE 流式响应。
    pub client_wants_stream: bool,
    /// 稳定提示词缓存键（同时下发到 `session-id` 与 `thread-id` 头）。
    pub prompt_cache_key: Option<String>,
    /// 请求模型 ID（用于 `X-Codex-Routing-Hint`）。
    pub model: Option<String>,
    /// 归一化后的 `service_tier`（`priority` / `ultrafast`）。
    pub service_tier: Option<String>,
    /// 请求侧被清洗改名的声明工具映射 `(cleaned_name, original_name)`，供响应侧反向还原。
    pub renamed_tools: Vec<(String, String)>,
}

fn make_text_message(role: &str, part_type: &str, text: String) -> Value {
    let mut part = Map::new();
    part.insert("type".into(), Value::String(part_type.into()));
    part.insert("text".into(), Value::String(text));
    let mut msg = Map::new();
    msg.insert("type".into(), Value::String("message".into()));
    msg.insert("role".into(), Value::String(role.into()));
    msg.insert("content".into(), Value::Array(vec![Value::Object(part)]));
    Value::Object(msg)
}

fn extract_message_text(item: &Value) -> String {
    match item.get("content") {
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|p| {
                p.get("text")
                    .and_then(Value::as_str)
                    .or_else(|| p.get("input_text").and_then(Value::as_str))
                    .or_else(|| p.get("output_text").and_then(Value::as_str))
            })
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn promote_system_messages(obj: &mut Map<String, Value>) -> Option<String> {
    let Some(Value::Array(items)) = obj.get_mut("input") else {
        return None;
    };
    let mut collected = Vec::new();
    let mut remaining = Vec::with_capacity(items.len());
    for item in items.drain(..) {
        let is_system = item
            .get("role")
            .and_then(Value::as_str)
            .is_some_and(|r| r.eq_ignore_ascii_case("system"));
        if is_system {
            let text = extract_message_text(&item);
            if !text.is_empty() {
                collected.push(text);
            }
        } else {
            remaining.push(item);
        }
    }
    *items = remaining;
    (!collected.is_empty()).then(|| collected.join("\n\n"))
}

fn is_call_item_type(ty: &str) -> bool {
    ty.ends_with("_call")
}

fn is_call_output_item_type(ty: &str) -> bool {
    ty.ends_with("_call_output")
}

fn is_standalone_notification_output(ty: &str, m: &Map<String, Value>) -> bool {
    matches!(ty, "function_call_output" | "custom_tool_call_output")
        && m.get("call_id")
            .and_then(Value::as_str)
            .is_none_or(|s| s.trim().is_empty())
}

fn normalize_call_id(raw: &str) -> String {
    if raw.len() > 64 {
        sha256_hex(raw.trim().as_bytes())
    } else {
        raw.to_string()
    }
}

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn output_item_to_text(item: &Map<String, Value>) -> String {
    let raw = match item.get("output") {
        Some(Value::String(s)) => s.clone(),
        Some(other) => serde_json::to_string(other).unwrap_or_default(),
        None => String::new(),
    };
    if raw.len() > MAX_ORPHAN_OUTPUT_BYTES {
        format!(
            "{}\n...[truncated]",
            truncate_utf8_bytes(&raw, MAX_ORPHAN_OUTPUT_BYTES)
        )
    } else {
        raw
    }
}

fn expected_output_type(call_ty: &str) -> Option<&'static str> {
    match call_ty {
        "function_call" => Some("function_call_output"),
        "local_shell_call" => Some("local_shell_call_output"),
        "custom_tool_call" => Some("custom_tool_call_output"),
        _ => None,
    }
}

fn call_output_matches(expected: &str, actual: &str) -> bool {
    expected == actual
        || (actual == "function_call_output" && expected == "local_shell_call_output")
}

fn lookup_pair<'a>(pairs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    pairs
        .iter()
        .rev()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

fn set_pair(pairs: &mut Vec<(String, String)>, key: String, val: String) {
    if let Some((_, existing)) = pairs.iter_mut().find(|(k, _)| k == &key) {
        *existing = val;
    } else {
        pairs.push((key, val));
    }
}

/// 清洗 `input[]`（按上游 Codex Responses 校验规范）：
/// - 丢弃 `type == "item_reference"`；
/// - 可选丢弃跨厂商无 `encrypted_content` 但含明文 `content` 的 `reasoning` 项（`/compact` 场景防 400）；
/// - 放行无 `call_id` 的独立 `function_call_output` / `custom_tool_call_output` 通知项；
/// - 将所有残留 `role == "system"` 转为 `role == "developer"`；
/// - 剥离 `id`（仅保留独立通知项）与 `message`/`reasoning` 的 `status`；
/// - 对超 64 字节的 `call_id` 统一做 SHA-256 64 字符映射（call 与 output 成对一致）；
/// - 将缺少配对 call 或类型不匹配的孤儿 `*_call_output` 转为 assistant 文本消息（超 16 KiB 安全截断），防止 400。
fn sanitize_input_items(obj: &mut Map<String, Value>, strip_foreign_reasoning: bool) {
    let Some(Value::Array(items)) = obj.get_mut("input") else {
        return;
    };

    // Pass 1: collect valid call_ids (with expected output type) and long-id remapping
    let mut call_types: Vec<(String, String)> = Vec::new();
    let mut id_remap: Vec<(String, String)> = Vec::new();
    for item in items.iter() {
        let Some(m) = item.as_object() else {
            continue;
        };
        let ty = m.get("type").and_then(Value::as_str).unwrap_or_default();
        if (is_call_item_type(ty) || is_call_output_item_type(ty) || ty == "tool_search_output")
            && let Some(cid) = m
                .get("call_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            let norm = normalize_call_id(cid);
            if norm != cid {
                set_pair(&mut id_remap, cid.to_string(), norm.clone());
            }
            if is_call_item_type(ty) {
                let want = expected_output_type(ty)
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("{ty}_output"));
                set_pair(&mut call_types, norm, want);
            }
        }
    }

    // Pass 2: sanitize each item in place
    let mut cleaned = Vec::with_capacity(items.len());
    for mut item in items.drain(..) {
        let Some(m) = item.as_object_mut() else {
            cleaned.push(item);
            continue;
        };
        let ty = m
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if ty == "item_reference" {
            continue;
        }
        if strip_foreign_reasoning
            && ty == "reasoning"
            && m.get("encrypted_content")
                .and_then(Value::as_str)
                .is_none_or(|s| s.trim().is_empty())
            && m.get("content").is_some()
        {
            continue;
        }
        // Codex 原生独立通知（无 call_id 的 function_call_output / custom_tool_call_output）原样保留
        if is_standalone_notification_output(&ty, m) {
            cleaned.push(item);
            continue;
        }
        if m.get("role")
            .and_then(Value::as_str)
            .is_some_and(|r| r.eq_ignore_ascii_case("system"))
        {
            m.insert("role".into(), Value::String("developer".into()));
        }

        // Strip `id` except standalone notification items without `call_id`
        let keep_id = ty == "notification" && !m.contains_key("call_id");
        if !keep_id {
            m.remove("id");
        }
        // Strip `status` on message / reasoning items (400 under store: false)
        if matches!(ty.as_str(), "message" | "reasoning") || m.contains_key("role") {
            m.remove("status");
        }

        if (is_call_item_type(&ty) || ty == "tool_search_output")
            && let Some(cid) = m.get("call_id").and_then(Value::as_str).map(str::to_string)
            && let Some(mapped) = lookup_pair(&id_remap, cid.trim())
        {
            m.insert("call_id".into(), Value::String(mapped.to_string()));
        } else if is_call_output_item_type(&ty) {
            let cid = m
                .get("call_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or_default()
                .to_string();
            let mapped = lookup_pair(&id_remap, &cid)
                .map(str::to_string)
                .unwrap_or_else(|| normalize_call_id(&cid));
            let matched = lookup_pair(&call_types, &mapped)
                .is_some_and(|want| call_output_matches(want, &ty));
            if cid.is_empty() || !matched {
                let text = output_item_to_text(m);
                let label = if cid.is_empty() {
                    text
                } else {
                    format!("[tool output for {cid}]\n{text}")
                };
                cleaned.push(make_text_message("assistant", "output_text", label));
                continue;
            }
            if mapped != cid {
                m.insert("call_id".into(), Value::String(mapped));
            }
        }

        cleaned.push(item);
    }
    *items = cleaned;
}

/// 判断模型是否将顶层 `instructions` 拼接在 `input` 之后计费（GPT-6.2 及之后）。
///
/// 对此类模型把 `instructions` 下沉为 `input[0]` 的 `developer` 消息可显著提升 Prompt Cache 命中率。
pub fn instructions_after_input(model: &str) -> bool {
    let bare = model
        .trim()
        .rsplit_once('/')
        .map_or(model.trim(), |(_, rest)| rest)
        .to_ascii_lowercase();
    let Some(rest) = bare.strip_prefix("gpt-") else {
        return false;
    };
    let version_part = rest.split('-').next().unwrap_or(rest);
    if version_part.is_empty() {
        return false;
    }
    let mut parts = version_part.split('.');
    let Some(major_str) = parts.next() else {
        return false;
    };
    let Ok(major) = major_str.parse::<u32>() else {
        return false;
    };
    let minor = match parts.next() {
        None => 0,
        Some(minor_str) => match minor_str.parse::<u32>() {
            Ok(v) => v,
            Err(_) => return false,
        },
    };
    if parts.next().is_some() {
        return false;
    }
    major > 6 || (major == 6 && minor >= 2)
}

fn first_line(s: &str) -> &str {
    let trimmed = s.trim();
    trimmed.split('\n').next().unwrap_or(trimmed).trim_end()
}

fn prepend_developer_message(obj: &mut Map<String, Value>, text: &str) {
    let msg = make_text_message("developer", "input_text", text.to_string());
    if let Some(Value::Array(items)) = obj.get_mut("input") {
        items.insert(0, msg);
    } else {
        obj.insert("input".into(), Value::Array(vec![msg]));
    }
}

fn normalize_reasoning_and_include(obj: &mut Map<String, Value>, lite: bool) {
    let mut effort = String::new();
    if let Some(Value::Object(reasoning)) = obj.get_mut("reasoning") {
        if let Some(raw_effort) = reasoning
            .get("effort")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let mapped = match raw_effort.to_ascii_lowercase().as_str() {
                "ultra" => "max".to_string(),
                "persistent" => "disabled".to_string(),
                other => other.to_string(),
            };
            reasoning.insert("effort".into(), Value::String(mapped.clone()));
            effort = mapped;
        }
        if effort != "none" && !lite && !reasoning.contains_key("summary") {
            reasoning.insert("summary".into(), Value::String("auto".into()));
        }
    }

    if effort == "none" {
        obj.remove("include");
        return;
    }

    const ENCRYPTED_REASONING: &str = "reasoning.encrypted_content";
    match obj.get_mut("include") {
        Some(Value::Array(arr)) => {
            if !arr.iter().any(|v| v.as_str() == Some(ENCRYPTED_REASONING)) {
                arr.push(Value::String(ENCRYPTED_REASONING.into()));
            }
        }
        _ => {
            obj.insert(
                "include".into(),
                Value::Array(vec![Value::String(ENCRYPTED_REASONING.into())]),
            );
        }
    }
}

/// 在指令改写/下沉前基于「原始 instructions + 到第一条 user 消息为止的完整 input 序列」推导稳定会话键
/// （无 user 消息时返回 `None`，保留客户端自带 session 头）。
fn derive_prompt_cache_key(caller_instructions: &str, items: &[Value]) -> Option<String> {
    let mut material = Vec::with_capacity(caller_instructions.len() + 256);
    material.extend_from_slice(caller_instructions.as_bytes());
    let mut found_user = false;
    for item in items {
        if let Ok(bytes) = serde_json::to_vec(item) {
            material.extend_from_slice(&bytes);
        }
        if item
            .get("role")
            .and_then(Value::as_str)
            .is_some_and(|r| r.eq_ignore_ascii_case("user"))
        {
            found_user = true;
            break;
        }
    }
    if !found_user {
        return None;
    }
    Some(uuid_v4_from_seed(&sha256_digest(&material)))
}

fn normalize_service_tier(obj: &mut Map<String, Value>) -> Option<String> {
    let raw = obj.remove("service_tier")?;
    let tier = raw.as_str()?.trim().to_ascii_lowercase();
    let mapped = match tier.as_str() {
        "fast" | "priority" => "priority",
        "ultrafast" => "ultrafast",
        _ => return None,
    };
    obj.insert("service_tier".into(), Value::String(mapped.into()));
    Some(mapped.to_string())
}

/// 规整 `/v1/responses/compact` 请求体：清洗 `input[]`（含剥离跨厂商无 `encrypted_content` 的明文 reasoning）、
/// 规整 `input_audio` 并清洗非法工具名，避免跨厂商对话切换后压缩触发 400。
pub fn normalize_compact_body(raw: &[u8]) -> Result<PreparedRequest, PluginError> {
    let mut v: Value = serde_json::from_slice(raw)
        .map_err(|_| PluginError::invalid_input("ChatGPT Codex 压缩请求体必须是合法 JSON"))?;
    let Some(obj) = v.as_object_mut() else {
        return Err(PluginError::invalid_input(
            "ChatGPT Codex 压缩请求体必须是 JSON 对象",
        ));
    };
    let model = obj
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let prompt_cache_key = obj
        .get("prompt_cache_key")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    sanitize_input_items(obj, true);
    normalize_input_audio(obj);
    let renamed_tools = sanitize_tool_names_with_map(obj);
    let service_tier = normalize_service_tier(obj);

    let body = serde_json::to_vec(&v)
        .map_err(|_| PluginError::internal("序列化 ChatGPT Codex 压缩请求体失败"))?;
    Ok(PreparedRequest {
        body,
        client_wants_stream: true,
        prompt_cache_key,
        model,
        service_tier,
        renamed_tools,
    })
}

/// 将标准 OpenAI Responses JSON 规整为 ChatGPT Codex 后端接受的格式（可选注入缓存的 `base_instructions`）。
pub fn normalize_responses_body_with_instructions(
    raw: &[u8],
    cached_base_instructions: Option<&str>,
) -> Result<PreparedRequest, PluginError> {
    let mut v: Value = serde_json::from_slice(raw)
        .map_err(|_| PluginError::invalid_input("ChatGPT Codex 请求体必须是合法 JSON"))?;
    let Some(obj) = v.as_object_mut() else {
        return Err(PluginError::invalid_input(
            "ChatGPT Codex 请求体必须是 JSON 对象",
        ));
    };

    let client_wants_stream = obj.get("stream").and_then(Value::as_bool).unwrap_or(false);
    let model = obj
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    if let Some(Value::String(text)) = obj.get("input").cloned() {
        obj.insert(
            "input".into(),
            Value::Array(vec![make_text_message("user", "input_text", text)]),
        );
    }

    // 在 instructions 改写/下沉前基于原始 caller_instructions + input 推导稳定 prompt_cache_key，
    // 确保 GPT-6.2+ 指令下沉不影响缓存键区分度；无 user 消息时不覆写客户端自带 session 头。
    let caller_instructions_raw = obj
        .get("instructions")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let prompt_cache_key = obj
        .get("prompt_cache_key")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            let items = obj.get("input").and_then(Value::as_array)?;
            let derived = derive_prompt_cache_key(&caller_instructions_raw, items)?;
            obj.insert("prompt_cache_key".into(), Value::String(derived.clone()));
            Some(derived)
        });

    let caller_instructions = {
        let t = caller_instructions_raw.trim();
        (!t.is_empty()).then(|| t.to_string())
    };
    let base_instr = cached_base_instructions
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let lite = caller_instructions.is_none() && is_responses_lite(obj);

    let resolved_top_instructions: Option<String> = if lite {
        None
    } else {
        match (caller_instructions, base_instr) {
            (Some(caller), Some(base)) if first_line(&caller) != first_line(base) => {
                // 非 Codex 客户端提供了自定义 instructions：下沉为 input[0] developer 消息，顶层使用模型官方 base_instructions
                prepend_developer_message(obj, &caller);
                Some(base.to_string())
            }
            (Some(caller), _) => Some(caller),
            (None, Some(base)) => {
                if let Some(promoted) = promote_system_messages(obj) {
                    prepend_developer_message(obj, &promoted);
                }
                Some(base.to_string())
            }
            (None, None) => {
                let promoted = promote_system_messages(obj);
                Some(promoted.unwrap_or_else(|| DEFAULT_INSTRUCTIONS.to_string()))
            }
        }
    };

    if let Some(top_instr) = resolved_top_instructions {
        if model.as_deref().is_some_and(instructions_after_input) {
            // GPT-6.2+ 顶层 instructions 在 input 后读取且不命中缓存：下沉为 input[0] developer 消息
            prepend_developer_message(obj, &top_instr);
            obj.remove("instructions");
        } else {
            obj.insert("instructions".into(), Value::String(top_instr));
        }
    }

    // 无论 instructions 是否已存在，始终清洗 input[]（含独立通知、残留 system -> developer、id/status、call_id 长度与孤儿输出）与音频格式
    sanitize_input_items(obj, false);
    normalize_input_audio(obj);

    let service_tier = normalize_service_tier(obj);

    // 历史含 web_search_call 但未声明搜索工具时补注入缓存模式 web_search，防止后端报 response protection is unavailable
    ensure_cached_web_search(obj, lite);
    // 清洗非法工具名并规整 Function Tool 的 strict 字段与 schema
    let renamed_tools = sanitize_tool_names_with_map(obj);
    normalize_tool_strict(obj);

    let missing_tool_choice = match obj.get("tool_choice") {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => s.trim().is_empty(),
        _ => false,
    };
    if missing_tool_choice {
        obj.insert("tool_choice".into(), Value::String("auto".into()));
    }

    if !obj.contains_key("parallel_tool_calls") {
        obj.insert("parallel_tool_calls".into(), Value::Bool(true));
    }
    if !obj.contains_key("text") {
        let mut text_obj = Map::new();
        text_obj.insert("verbosity".into(), Value::String("medium".into()));
        obj.insert("text".into(), Value::Object(text_obj));
    }
    normalize_reasoning_and_include(obj, lite);

    obj.insert("store".into(), Value::Bool(false));
    obj.insert("stream".into(), Value::Bool(true));

    for key in UNSUPPORTED_FIELDS {
        obj.remove(*key);
    }

    let body = serde_json::to_vec(&v)
        .map_err(|_| PluginError::internal("序列化 ChatGPT Codex 请求体失败"))?;
    Ok(PreparedRequest {
        body,
        client_wants_stream,
        prompt_cache_key,
        model,
        service_tier,
        renamed_tools,
    })
}

/// 将标准 OpenAI Responses JSON 规整为 ChatGPT Codex 后端接受的格式。
pub fn normalize_responses_body(raw: &[u8]) -> Result<PreparedRequest, PluginError> {
    normalize_responses_body_with_instructions(raw, None)
}

/// 从 ChatGPT Codex SSE 响应流中提取终态 Responses JSON（供 `stream: false` 客户端使用）。
///
/// ChatGPT 后端的 `response.completed` 经常省略已在 `response.output_item.done` 下发的 `output[]`，
/// 此处自动收集所有 `response.output_item.done` 条目并在 `completed.output` 为空时回填。
pub fn extract_completed_response_from_sse(raw_sse: &[u8]) -> Result<Value, PluginError> {
    let text = String::from_utf8_lossy(raw_sse);
    let mut event_name = String::new();
    let mut data_lines: Vec<&str> = Vec::new();
    let mut completed: Option<Value> = None;
    let mut done_items: Vec<Value> = Vec::new();
    let mut last_error: Option<String> = None;

    let flush = |ev: &mut String,
                 lines: &mut Vec<&str>,
                 done: &mut Option<Value>,
                 collected_items: &mut Vec<Value>,
                 err_out: &mut Option<String>| {
        if lines.is_empty() {
            ev.clear();
            return;
        }
        let payload = lines.join("\n");
        lines.clear();
        let trimmed = payload.trim();
        if trimmed.is_empty() || trimmed == "[DONE]" {
            ev.clear();
            return;
        }
        if let Ok(mut val) = serde_json::from_str::<Value>(trimmed) {
            let kind = val
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or(ev.as_str());
            match kind {
                "response.output_item.done" => {
                    if let Some(item) = val.get_mut("item").filter(|i| i.is_object()) {
                        collected_items.push(std::mem::take(item));
                    }
                }
                "response.completed" | "response.incomplete" | "response.failed" => {
                    if let Some(resp) = val.get_mut("response").filter(|r| r.is_object()) {
                        *done = Some(std::mem::take(resp));
                    }
                }
                "error" => {
                    let msg = val
                        .pointer("/error/message")
                        .or_else(|| val.get("message"))
                        .and_then(Value::as_str)
                        .unwrap_or("ChatGPT Codex 流式响应返回错误");
                    *err_out = Some(msg.to_string());
                }
                _ => {}
            }
        }
        ev.clear();
    };

    for raw_line in text.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            flush(
                &mut event_name,
                &mut data_lines,
                &mut completed,
                &mut done_items,
                &mut last_error,
            );
            continue;
        }
        if let Some(rest) = line.strip_prefix("event:") {
            event_name = rest.trim().to_string();
        } else if let Some(rest) = line.strip_prefix("data:") {
            data_lines.push(rest.trim_start());
        }
    }
    flush(
        &mut event_name,
        &mut data_lines,
        &mut completed,
        &mut done_items,
        &mut last_error,
    );

    if let Some(mut resp) = completed {
        if !done_items.is_empty()
            && let Some(obj) = resp.as_object_mut()
        {
            let empty_output = obj
                .get("output")
                .and_then(Value::as_array)
                .is_none_or(Vec::is_empty);
            if empty_output {
                obj.insert("output".into(), Value::Array(done_items));
            }
        }
        return Ok(resp);
    }
    if let Some(msg) = last_error {
        return Err(PluginError::internal(msg));
    }
    Err(PluginError::internal(
        "ChatGPT Codex 流式响应未包含终态 response.completed 事件",
    ))
}
