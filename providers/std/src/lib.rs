//! `provider-std`：标准协议模型供应商（`provider` 多例槽位）。
//!
//! 设置（模块 `default`）`instances` 中每个键是一个 provider id；未配置时内置 `openai` / `anthropic` / `gemini`：
//!
//! ```json
//! {"instances": {
//!   "openai":   {"kind": "openai",    "base_url": "https://api.openai.com"},
//!   "deepseek": {"kind": "openai",    "base_url": "https://api.deepseek.com"},
//!   "claude":   {"kind": "anthropic", "base_url": "https://api.anthropic.com"},
//!   "gemini":   {"kind": "gemini",    "base_url": "https://generativelanguage.googleapis.com/v1beta/openai"}
//! }}
//! ```
//!
//! `gemini` 同时支持两类上游入口：
//! - Gemini 原生协议（网关路径 `/v1beta/models/{model}:generateContent` / `:streamGenerateContent`）：
//!   发往 `{root}/v1beta/models/{model}:{action}[?query]` 并附带 `x-goog-api-key`；
//! - OpenAI 兼容协议（`/v1/chat/completions` 等）：继续走 `.../v1beta/openai/...` + `Authorization: Bearer`。
//!
//! `call` 从宿主 KeyPool（`cred.pool`，缺省为 provider id）领 Key，仅替换鉴权与逐跳头（原生 Agent 的
//! `User-Agent` 及自定义头一律原样透传），**请求体与响应体句柄原样直通**（字节不进 Wasm 内存），并按上游状态码回报 KeyPool：
//! `429` 冷却（遵循 `Retry-After`）、`401/403` 摘除、`5xx` 指数退避。跨源回退由网关负责。
//! 自定义 `base_url` 的主机需要用户在宿主界面授权（`granted-hosts`）。

use std::collections::BTreeSet;

use serde_json::{Map, Value, json};
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::{
    extract_model_protocols_and_apis, header, infer_passthrough_protocol_from_id,
    is_passthrough_protocol, join_url, without_headers,
};

/// 不透传给上游的请求头：客户端自带凭据与宿主保留头（其余如 `User-Agent` 一律原样保留）。
/// 不转发给上游的客户端凭据头与宿主保留 / 逐跳头（复用 `zenpie-plugins-kit`）。
pub use zenpie_plugins_kit::STRIPPED_HEADERS;

/// 判断路径是否为 Gemini 原生协议入口。
pub fn is_gemini_native_path(path: &str) -> bool {
    path == "/v1beta/models"
        || path.starts_with("/v1beta/models?")
        || path.starts_with("/v1beta/models/")
        || path.starts_with("/v1/models/")
        || path.starts_with("/v1beta/publishers/")
        || path.starts_with("/v1/publishers/")
}

/// 一个已解析的供应商实例。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Instance {
    /// id。
    pub id: String,
    /// `openai` / `anthropic` / `gemini`。
    pub kind: String,
    /// 基础地址。
    pub base_url: String,
}

impl Instance {
    /// 支持的全部对外协议（路由按它过滤候选）。
    pub fn protocols(&self) -> &'static [&'static str] {
        match self.kind.as_str() {
            "anthropic" => &["anthropic"],
            "gemini" => &["gemini", "openai"],
            _ => &["openai"],
        }
    }

    /// 主对外协议。
    pub fn protocol(&self) -> &'static str {
        self.protocols()[0]
    }

    /// 网关路径对应的上游地址：
    /// - `gemini` 接到 `/v1beta/models/...`（原生协议）时，去掉 `base_url` 尾部可能带的 `/v1beta/openai` 后直拼；
    /// - `gemini` 接到 `/v1/...`（OpenAI 兼容）且 `base_url` 指向 `/v1beta/openai` 时，去掉 `/v1` 前缀。
    pub fn upstream_url(&self, path: &str) -> String {
        if self.kind == "gemini" {
            let trimmed = self.base_url.trim_end_matches('/');
            if is_gemini_native_path(path) {
                let root = trimmed
                    .strip_suffix("/v1beta/openai")
                    .or_else(|| trimmed.strip_suffix("/v1beta"))
                    .or_else(|| trimmed.strip_suffix("/v1"))
                    .unwrap_or(trimmed);
                return join_url(root, path);
            }
            if trimmed.ends_with("/v1beta/openai") {
                return join_url(trimmed, path.strip_prefix("/v1").unwrap_or(path));
            }
        }
        join_url(&self.base_url, path)
    }

    /// 按网关路径组装鉴权与协议头（清掉客户端凭据与保留头，原样保留 `User-Agent` 等原生 Agent 头）。
    pub fn auth_headers_for_path(
        &self,
        client_headers: &Value,
        secret: &str,
        path: &str,
    ) -> Vec<Value> {
        let mut h = without_headers(client_headers, STRIPPED_HEADERS);
        match (self.kind.as_str(), is_gemini_native_path(path)) {
            ("anthropic", _) => {
                h.push(header("x-api-key", secret));
                if zenpie_plugins_kit::header_value(client_headers, "anthropic-version").is_none() {
                    h.push(header("anthropic-version", "2023-06-01"));
                }
            }
            ("gemini", true) => {
                h.push(header("x-goog-api-key", secret));
            }
            _ => h.push(header("authorization", &format!("Bearer {secret}"))),
        }
        h
    }

    /// 鉴权与协议头（兼容 OpenAI / Anthropic 默认路径）。
    pub fn auth_headers(&self, client_headers: &Value, secret: &str) -> Vec<Value> {
        self.auth_headers_for_path(client_headers, secret, "")
    }

    /// 供 `provider.models` 调用的上游模型列表入口及对应鉴权路径。
    ///
    /// - `gemini` 使用 OpenAI 兼容基址（`.../v1beta/openai`）时走 `/v1/models`（映射到 `.../v1beta/openai/models` + Bearer）；
    /// - `gemini` 使用原生基址（如 `https://generativelanguage.googleapis.com`）时走 `/v1beta/models` + `x-goog-api-key`；
    /// - `openai` / `anthropic` 等标准供应商走 `/v1/models`。
    pub fn models_request_path(&self) -> &'static str {
        if self.kind == "gemini"
            && !self
                .base_url
                .trim_end_matches('/')
                .ends_with("/v1beta/openai")
        {
            "/v1beta/models"
        } else {
            "/v1/models"
        }
    }
}

fn normalize_efforts(val: Option<&Value>) -> Vec<String> {
    let Some(arr) = val.and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in arr {
        let Some(raw) = item.as_str() else {
            continue;
        };
        let norm = raw.trim().to_ascii_lowercase();
        if !norm.is_empty() && !out.contains(&norm) {
            out.push(norm);
        }
    }
    out
}

fn parse_claude_version(bare: &str) -> Option<(&'static str, u32, u32)> {
    if !bare.contains("claude") {
        return None;
    }
    let family = if bare.contains("opus") {
        "opus"
    } else if bare.contains("sonnet") {
        "sonnet"
    } else if bare.contains("haiku") {
        "haiku"
    } else if bare.contains("fable") {
        "fable"
    } else if bare.contains("mythos") {
        "mythos"
    } else {
        ""
    };
    let tokens: Vec<&str> = bare
        .split(['-', '_', '@', ':'])
        .filter(|t| !t.is_empty())
        .collect();
    for (idx, tok) in tokens.iter().enumerate() {
        if let Some((maj_s, min_s)) = tok.split_once('.') {
            let min_head = min_s.split('.').next().unwrap_or(min_s);
            if let (Ok(maj), Ok(min)) = (maj_s.parse::<u32>(), min_head.parse::<u32>())
                && (3..=9).contains(&maj)
                && min <= 99
            {
                return Some((family, maj, min));
            }
        }
        if tok.len() == 1
            && let Ok(maj) = tok.parse::<u32>()
            && (3..=9).contains(&maj)
        {
            if let Some(next) = tokens.get(idx + 1)
                && next.len() <= 2
                && let Ok(min) = next.parse::<u32>()
            {
                return Some((family, maj, min));
            }
            return Some((family, maj, 0));
        }
    }
    None
}

fn infer_known_reasoning(model_id: &str) -> Option<(bool, &'static [&'static str])> {
    let lower = model_id.trim().to_ascii_lowercase();
    let bare = lower.rsplit_once('/').map_or(lower.as_str(), |(_, b)| b);
    if bare.contains("non-reasoning")
        || bare.ends_with("-chat")
        || bare.contains("-chat-latest")
        || bare.starts_with("gpt-4")
        || bare.starts_with("gpt-3.5")
        || bare.starts_with("chatgpt-4o")
    {
        return Some((false, &[]));
    }
    if let Some((family, maj, min)) = parse_claude_version(bare) {
        if maj >= 5 || (maj == 4 && min >= 7) {
            return Some((true, &["low", "medium", "high", "xhigh", "max"]));
        }
        if maj == 4 && min == 6 {
            return Some((true, &["low", "medium", "high", "max"]));
        }
        if maj == 4 && min == 5 && family == "opus" {
            return Some((true, &["low", "medium", "high"]));
        }
        if (maj == 4 && min <= 5) || (maj == 3 && min >= 7) {
            return Some((true, &["low", "medium", "high", "max"]));
        }
        return Some((false, &[]));
    }
    if bare == "gpt-5-pro" || bare.starts_with("gpt-5-pro-") {
        return Some((true, &["high"]));
    }
    if bare.starts_with("gpt-5.") && bare.contains("-pro") {
        return Some((true, &["medium", "high", "xhigh"]));
    }
    if bare.starts_with("gpt-6") || bare.starts_with("gpt-5.6") || bare.starts_with("gpt-daybreak")
    {
        if bare.contains("astra") || bare.starts_with("gpt-6.1-sol") || bare.starts_with("gpt-6.2")
        {
            return Some((true, &["low", "medium", "high", "xhigh", "max"]));
        }
        return Some((true, &["none", "low", "medium", "high", "xhigh", "max"]));
    }
    if bare.starts_with("gpt-5.2")
        || bare.starts_with("gpt-5.3")
        || bare.starts_with("gpt-5.4")
        || bare.starts_with("gpt-5.5")
    {
        if bare.starts_with("gpt-5.2-codex") {
            return Some((true, &["low", "medium", "high", "xhigh"]));
        }
        return Some((true, &["none", "low", "medium", "high", "xhigh"]));
    }
    if bare.starts_with("gpt-5.1") {
        if bare.contains("-codex-max") {
            return Some((true, &["low", "medium", "high", "xhigh"]));
        }
        if bare.contains("-codex") {
            return Some((true, &["low", "medium", "high"]));
        }
        return Some((true, &["none", "low", "medium", "high"]));
    }
    if bare == "gpt-5"
        || bare.starts_with("gpt-5-mini")
        || bare.starts_with("gpt-5-nano")
        || bare.starts_with("gpt-5-2025")
    {
        return Some((true, &["minimal", "low", "medium", "high"]));
    }
    if bare.starts_with("gpt-5-codex") {
        return Some((true, &["low", "medium", "high"]));
    }
    if bare.starts_with("o1") || bare.starts_with("o3") || bare.starts_with("o4") {
        let next = bare.as_bytes().get(2).copied();
        if matches!(next, None | Some(b'-' | b'.' | b'_')) {
            return Some((true, &["low", "medium", "high"]));
        }
    }
    if bare.starts_with("gemini-4-neon") || bare.starts_with("gemini-4-hydrogen") {
        return Some((true, &["low", "medium", "high", "xhigh"]));
    }
    if bare.starts_with("gemini-4-") {
        return Some((true, &["low", "medium", "high"]));
    }
    if bare.starts_with("gemini-3") {
        if bare.contains("-image") {
            if bare.contains("flash") {
                return Some((true, &["minimal", "high"]));
            }
            return Some((true, &["low", "high"]));
        }
        if bare.contains("flash")
            && !bare.starts_with("gemini-3.7")
            && !bare.starts_with("gemini-3.8")
        {
            return Some((true, &["minimal", "low", "medium", "high"]));
        }
        return Some((true, &["low", "medium", "high"]));
    }
    if bare.starts_with("gemini-2.5-pro") {
        return Some((true, &["low", "medium", "high", "max"]));
    }
    if bare.starts_with("gemini-2.5-flash") && !bare.contains("-image") && !bare.contains("-tts") {
        return Some((true, &["none", "low", "medium", "high", "max"]));
    }
    None
}

fn attach_reasoning_metadata(
    model_id: &str,
    src: &Map<String, Value>,
    entry: &mut Map<String, Value>,
) {
    let efforts = normalize_efforts(
        src.get("reasoning_efforts")
            .or_else(|| src.get("supported_reasoning_efforts"))
            .or_else(|| {
                src.get("capabilities")
                    .and_then(|c| c.get("reasoning_efforts"))
            }),
    );
    let explicit_disabled = src
        .get("capabilities")
        .and_then(|c| c.get("reasoning"))
        .and_then(Value::as_bool)
        == Some(false);
    if !efforts.is_empty() && !explicit_disabled {
        entry.insert("reasoning_efforts".into(), json!(efforts));
        entry
            .entry("capabilities")
            .or_insert_with(|| json!({"reasoning": true}));
    } else if !explicit_disabled && src.get("thinking").and_then(Value::as_bool) == Some(true) {
        let inferred = infer_known_reasoning(model_id)
            .filter(|(r, _)| *r)
            .map(|(_, e)| e)
            .filter(|e| !e.is_empty())
            .unwrap_or(&["low", "medium", "high"]);
        entry.insert("reasoning_efforts".into(), json!(inferred));
        entry
            .entry("capabilities")
            .or_insert_with(|| json!({"reasoning": true}));
    } else if !explicit_disabled
        && let Some((reasoning, inferred)) = infer_known_reasoning(model_id)
    {
        if !entry.contains_key("capabilities") {
            entry.insert("capabilities".into(), json!({"reasoning": reasoning}));
        } else if let Some(caps) = entry.get_mut("capabilities").and_then(Value::as_object_mut) {
            caps.entry("reasoning").or_insert_with(|| json!(reasoning));
        }
        if reasoning && !inferred.is_empty() {
            entry.insert("reasoning_efforts".into(), json!(inferred));
        }
    }
    if let Some(default_effort) = src
        .get("default_reasoning_effort")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
    {
        entry.insert("default_reasoning_effort".into(), json!(default_effort));
    }
}

fn url_host_lower(raw_url: &str) -> String {
    let trimmed = raw_url.trim();
    let rest = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed);
    let authority = rest.split('/').next().unwrap_or("");
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    host_port
        .split(':')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
}

/// Infer structured `web_search` capability metadata for known upstream hosts & models.
fn infer_web_search_capability(inst: &Instance, model_id: &str) -> Option<Value> {
    let host = url_host_lower(&inst.base_url);
    let lower = model_id.trim().to_ascii_lowercase();
    let bare = lower.rsplit_once('/').map_or(lower.as_str(), |(_, b)| b);
    let is_image = bare.contains("-image")
        || bare.contains("imagen")
        || bare.contains("dall-e")
        || bare.contains("-tts");

    match host.as_str() {
        "api.anthropic.com" => Some(json!({
            "protocols": ["anthropic"],
            "with_function_tools": true,
            "quirks": [],
        })),
        "api.openai.com" => {
            let mut protos = vec!["openai_responses"];
            if bare.contains("search-preview") || bare.contains("-search") {
                protos.push("openai_chat");
            }
            Some(json!({
                "protocols": protos,
                "with_function_tools": true,
                "quirks": [],
            }))
        }
        "generativelanguage.googleapis.com" => {
            if bare.contains("gemini") && !is_image {
                Some(json!({
                    "protocols": ["gemini"],
                    "with_function_tools": false,
                    "quirks": [],
                }))
            } else {
                Some(json!({
                    "protocols": [],
                    "with_function_tools": false,
                    "quirks": [],
                }))
            }
        }
        "api.deepseek.com" => Some(json!({
            "protocols": ["anthropic", "openai_responses"],
            "with_function_tools": true,
            "quirks": ["deepseek_native_web_tools"],
        })),
        "api.x.ai" => Some(json!({
            "protocols": ["openai_responses"],
            "with_function_tools": true,
            "quirks": ["omit_include_sources"],
        })),
        h if h == "ark.cn-beijing.volces.com"
            || (h.starts_with("ark.") && h.ends_with(".volces.com")) =>
        {
            Some(json!({
                "protocols": ["openai_responses"],
                "with_function_tools": true,
                "quirks": ["ark_minimal_tool"],
            }))
        }
        "open.bigmodel.cn" | "api.z.ai" => Some(json!({
            "protocols": ["openai_responses"],
            "with_function_tools": true,
            "quirks": [],
        })),
        "openrouter.ai" => Some(json!({
            "protocols": ["openai_chat"],
            "with_function_tools": true,
            "quirks": ["openrouter_web_plugin"],
        })),
        _ => None,
    }
}

/// 过滤网关不支持的媒体 / 审核 / 旧补全基座模型（语音 / 生图 / 视频 / 审核），保留对话模型与透传模型（向量 / 重排 / 判定）。
fn is_unsupported_media_model(id: &str) -> bool {
    let lower = id.to_ascii_lowercase();
    for prefix in [
        "whisper-",
        "tts-",
        "dall-e-",
        "gpt-image-",
        "omni-moderation-",
        "text-moderation-",
        "babbage-",
        "davinci-",
        "sora-",
        "imagen-",
        "veo-",
        "aqa",
    ] {
        if lower == prefix || lower.starts_with(prefix) {
            return true;
        }
    }
    lower.contains("-transcribe") || lower.contains("-tts")
}

/// 解析 OpenAI / Anthropic（`{"data": [...]}`）及 Gemini 原生（`{"models": [...]}`）模型目录并归一化（纯函数）。
pub fn parse_models_response(inst: &Instance, body: &Value) -> Result<Vec<Value>, PluginError> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    let protocols = json!(inst.protocols());

    if let Some(items) = body
        .get("data")
        .and_then(Value::as_array)
        .or_else(|| body.as_array())
    {
        for item in items {
            let Some(obj) = item.as_object() else {
                continue;
            };
            let Some(raw_id) = obj
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let id = if inst.kind == "gemini" {
                raw_id.strip_prefix("models/").unwrap_or(raw_id)
            } else {
                raw_id
            };
            if id.is_empty() || is_unsupported_media_model(id) || !seen.insert(id.to_string()) {
                continue;
            }
            let mut entry = obj.clone();
            entry.insert("id".into(), json!(id));
            if !entry.get("name").is_some_and(Value::is_string) {
                let name = obj
                    .get("display_name")
                    .or_else(|| obj.get("displayName"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(id);
                entry.insert("name".into(), json!(name));
            }
            entry.entry("object").or_insert_with(|| json!("model"));
            let (extracted_protos, extracted_apis) = extract_model_protocols_and_apis(id, obj);
            let pure_passthrough = !extracted_protos.is_empty()
                && extracted_protos.iter().all(|p| is_passthrough_protocol(p));
            if pure_passthrough {
                entry.insert("protocols".into(), json!(extracted_protos));
                if !entry.get("supported_apis").is_some_and(Value::is_array)
                    && !extracted_apis.is_empty()
                {
                    entry.insert("supported_apis".into(), json!(extracted_apis));
                }
                entry.remove("reasoning_efforts");
                entry.remove("default_reasoning_effort");
            } else {
                let merged_protos: Vec<String> = if obj
                    .get("protocols")
                    .and_then(Value::as_array)
                    .is_some_and(|a| !a.is_empty())
                    && !extracted_protos.is_empty()
                {
                    extracted_protos
                } else {
                    let mut base: Vec<String> =
                        inst.protocols().iter().map(|s| (*s).to_string()).collect();
                    for p in extracted_protos {
                        if !base.iter().any(|x| x == &p) {
                            base.push(p);
                        }
                    }
                    base
                };
                entry.insert("protocols".into(), json!(merged_protos));
                attach_reasoning_metadata(id, obj, &mut entry);
                if !entry.contains_key("web_search")
                    && let Some(ws) = infer_web_search_capability(inst, id)
                {
                    entry.insert("web_search".into(), ws);
                }
            }
            out.push(Value::Object(entry));
        }
        return Ok(out);
    }

    if let Some(items) = body.get("models").and_then(Value::as_array) {
        for item in items {
            let Some(obj) = item.as_object() else {
                continue;
            };
            if let Some(methods) = obj
                .get("supportedGenerationMethods")
                .and_then(Value::as_array)
                && !methods.iter().any(|m| {
                    matches!(
                        m.as_str(),
                        Some("generateContent" | "streamGenerateContent")
                    )
                })
            {
                continue;
            }
            let Some(raw_id) = obj
                .get("baseModelId")
                .or_else(|| obj.get("name"))
                .or_else(|| obj.get("id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let id = raw_id.strip_prefix("models/").unwrap_or(raw_id);
            if id.is_empty()
                || is_unsupported_media_model(id)
                || infer_passthrough_protocol_from_id(id).is_some()
                || !seen.insert(id.to_string())
            {
                continue;
            }
            let name = obj
                .get("displayName")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(id);
            let mut entry = Map::new();
            entry.insert("id".into(), json!(id));
            entry.insert("name".into(), json!(name));
            entry.insert("object".into(), json!("model"));
            entry.insert("owned_by".into(), json!("google"));
            entry.insert("protocols".into(), protocols.clone());
            let mut limit = Map::new();
            if let Some(ctx) = obj.get("inputTokenLimit").and_then(Value::as_u64) {
                limit.insert("context".into(), json!(ctx));
            }
            if let Some(max_out) = obj.get("outputTokenLimit").and_then(Value::as_u64) {
                limit.insert("output".into(), json!(max_out));
            }
            if !limit.is_empty() {
                entry.insert("limit".into(), Value::Object(limit));
            }
            attach_reasoning_metadata(id, obj, &mut entry);
            if let Some(ws) = infer_web_search_capability(inst, id) {
                entry.insert("web_search".into(), ws);
            }
            out.push(Value::Object(entry));
        }
        return Ok(out);
    }

    Err(PluginError::internal(
        "上游模型列表缺少 data 或 models 数组",
    ))
}

fn builtin(id: &str) -> Option<Instance> {
    let (kind, base) = match id {
        "openai" => ("openai", "https://api.openai.com"),
        "anthropic" => ("anthropic", "https://api.anthropic.com"),
        "gemini" => (
            "gemini",
            "https://generativelanguage.googleapis.com/v1beta/openai",
        ),
        _ => return None,
    };
    Some(Instance {
        id: id.into(),
        kind: kind.into(),
        base_url: base.into(),
    })
}

/// 列出实例（纯函数）。
pub fn instances(settings: &Value) -> Vec<Instance> {
    match settings.get("instances").and_then(Value::as_object) {
        Some(map) if !map.is_empty() => map
            .iter()
            .map(|(id, v)| {
                let kind = v
                    .get("kind")
                    .and_then(Value::as_str)
                    .unwrap_or("openai")
                    .to_string();
                let base_url = v
                    .get("base_url")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or_else(|| builtin(&kind).map(|b| b.base_url))
                    .unwrap_or_default();
                Instance {
                    id: id.clone(),
                    kind,
                    base_url,
                }
            })
            .collect(),
        _ => ["openai", "anthropic", "gemini"]
            .iter()
            .filter_map(|id| builtin(id))
            .collect(),
    }
}

/// 按 id 查实例（纯函数）。
pub fn instance(settings: &Value, id: &str) -> Result<Instance, PluginError> {
    instances(settings)
        .into_iter()
        .find(|i| i.id == id)
        .ok_or_else(|| PluginError::invalid_input(format!("未知 provider `{id}`")))
}

/// 设置页声明（MasterDetail 1.0 视图 + `zenpie-decl 1.1` `config_schema`/`actions`/`status`）。
pub fn describe(settings: &Value) -> Value {
    let list = instances(settings);
    let rows: Vec<Value> = list
        .iter()
        .map(|i| json!([i.id, i.kind, i.base_url]))
        .collect();
    let custom_count = list
        .iter()
        .filter(|i| !matches!(i.id.as_str(), "openai" | "anthropic" | "gemini"))
        .count();
    json!({
        "layout": "master_detail",
        "nodes": [
            {"type": "table", "columns": ["Provider", "协议", "地址"], "rows": rows}
        ],
        "config_schema": {
            "title": "Standard Model Providers",
            "description": "Configure built-in OpenAI / Anthropic / Gemini API Keys or add custom OpenAI/Anthropic/Gemini-compatible endpoints (including local LAN/vLLM).",
            "module": "default",
            "fields": [
                {
                    "key": "openai_api_key",
                    "label": "OpenAI API Key",
                    "group": "Built-in Credentials",
                    "kind": { "type": "secret", "pool": "openai" },
                    "placeholder": "sk-..."
                },
                {
                    "key": "anthropic_api_key",
                    "label": "Anthropic API Key",
                    "group": "Built-in Credentials",
                    "kind": { "type": "secret", "pool": "anthropic" },
                    "placeholder": "sk-ant-..."
                },
                {
                    "key": "gemini_api_key",
                    "label": "Google Gemini API Key",
                    "group": "Built-in Credentials",
                    "kind": { "type": "secret", "pool": "gemini" },
                    "placeholder": "AIza..."
                },
                {
                    "key": "instances",
                    "label": "Custom Provider Instances",
                    "description": "JSON object mapping custom provider IDs to {\"kind\": \"openai\"|\"anthropic\"|\"gemini\", \"base_url\": \"...\"}.",
                    "group": "Custom Endpoints",
                    "kind": { "type": "json_object" },
                    "advanced": true
                },
                {
                    "key": "granted_hosts",
                    "label": "Allowed Custom Hosts",
                    "description": "Grant outbound HTTP/HTTPS access for custom endpoints.",
                    "group": "Custom Endpoints",
                    "kind": { "type": "allow_hosts" }
                }
            ]
        },
        "actions": [
            {
                "id": "test_connection",
                "label": "Test Provider Connection",
                "description": "Query `/models` on a configured provider instance (defaults to `openai`).",
                "style": "default",
                "inputs": [
                    {
                        "key": "provider_id",
                        "label": "Provider ID",
                        "kind": { "type": "text" },
                        "default": "openai",
                        "placeholder": "openai"
                    }
                ]
            }
        ],
        "status": {
            "summary": format!("{} provider instances ({} custom)", list.len(), custom_count),
            "tone": "ok",
            "items": [
                {
                    "label": "Active Instances",
                    "value": list.iter().map(|i| i.id.as_str()).collect::<Vec<_>>().join(", "),
                    "tone": "ok",
                    "mono": true
                },
                {
                    "label": "Custom Instances",
                    "value": custom_count.to_string(),
                    "tone": "neutral",
                    "mono": true
                },
                {
                    "label": "Private Network",
                    "value": "Allowed (RFC1918 / localhost)",
                    "tone": "neutral",
                    "mono": true
                }
            ],
            "notices": []
        }
    })
}

zenpie_plugin::abi_section!("provider-plugin");
zenpie_plugin::export!("provider", "list-providers", list_providers);
zenpie_plugin::export!("provider", "authorize", api_key_only);
zenpie_plugin::export!("provider", "finish", api_key_only);
zenpie_plugin::export!("provider", "refresh", api_key_only);
zenpie_plugin::export!("provider", "models", models);
zenpie_plugin::export!("provider", "call", call);
zenpie_plugin::export!("provider", "quota", api_key_only);
zenpie_plugin::export!("ui-decl", "describe", ui_describe);
zenpie_plugin::export!("ui-decl", "render-view", ui_describe);
zenpie_plugin::export!("ui-decl", "invoke-action", ui_invoke_action);

fn api_key_only(_: Value) -> Option<Value> {
    result(Err(PluginError::unsupported(
        "provider-std 使用 API Key，经 KeyPool 管理凭据",
    )))
}

#[cfg(target_arch = "wasm32")]
mod wasm {
    use super::*;
    use zenpie_plugin::guest::host;
    use zenpie_plugins_kit::{key_outcome, retry_after_ms, str_of, wasm::settings};

    pub fn list_providers(_: Value) -> Option<Value> {
        let list: Vec<Value> = instances(&settings("default"))
            .iter()
            .map(|i| json!({"id": i.id, "kind": i.kind, "protocols": i.protocols(), "auth": ["api_key"]}))
            .collect();
        result(Ok(Value::Array(list)))
    }

    fn pool_of(args: &Value) -> String {
        let p = str_of(&args["cred"], "pool");
        if p.is_empty() {
            str_of(args, "provider-id").to_string()
        } else {
            p.to_string()
        }
    }

    pub fn models(args: Value) -> Option<Value> {
        let outcome = (|| {
            let inst = instance(&settings("default"), str_of(&args, "provider-id"))?;
            let pool = pool_of(&args);
            let (key_id, secret) = host::keypool_acquire(&pool)?;
            let req_path = inst.models_request_path();
            let mut headers = inst.auth_headers_for_path(&Value::Null, &secret, req_path);
            headers.push(header("accept", "application/json"));
            let (status, resp_headers, body) = match zenpie_plugins_kit::wasm::http_json(
                "GET",
                &inst.upstream_url(req_path),
                headers,
                None,
                15_000,
            ) {
                Ok(r) => r,
                Err(e) => {
                    host::keypool_report(&pool, &key_id, "transient-error", None);
                    return Err(e);
                }
            };
            if matches!(status, 404 | 405) {
                host::keypool_report(&pool, &key_id, "ok", None);
                return Ok(Value::Array(Vec::new()));
            }
            let (outcome, retry) = key_outcome(status, retry_after_ms(&resp_headers));
            host::keypool_report(&pool, &key_id, outcome, retry);
            if status >= 400 {
                let msg = format!("获取 {} 模型列表失败：上游返回 {status}", inst.id);
                return Err(match status {
                    401 | 403 => PluginError::new("unauthorized", msg),
                    429 => PluginError::quota_exhausted(msg, retry),
                    _ => PluginError::internal(msg),
                });
            }
            Ok(Value::Array(parse_models_response(&inst, &body)?))
        })();
        result(outcome)
    }

    pub fn call(args: Value) -> Option<Value> {
        let outcome = (|| {
            let inst = instance(&settings("default"), str_of(&args, "provider-id"))?;
            let pool = pool_of(&args);
            let (key_id, secret) = host::keypool_acquire(&pool)?;
            let req = &args["req"];
            let gateway_path = str_of(req, "url");
            let upstream = json!({
                "method": req.get("method").and_then(Value::as_str).unwrap_or("POST"),
                "url": inst.upstream_url(gateway_path),
                "headers": inst.auth_headers_for_path(&req["headers"], &secret, gateway_path),
                // 句柄直通：客户端请求体不进 Wasm 内存
                "body": req.get("body").cloned().unwrap_or(Value::Null),
                "timeout-ms": req.get("timeout-ms").cloned().unwrap_or(json!(600_000)),
            });
            let resp = match host::http_send(&upstream) {
                Ok(r) => r,
                Err(e) => {
                    host::keypool_report(&pool, &key_id, "transient-error", None);
                    return Err(e);
                }
            };
            let status = resp.get("status").and_then(Value::as_u64).unwrap_or(0) as u16;
            let (outcome, retry) = key_outcome(status, retry_after_ms(&resp["headers"]));
            host::keypool_report(&pool, &key_id, outcome, retry);
            // 响应句柄原样交回网关（流式 SSE 直通）；状态码由网关决定是否跨源回退
            Ok(resp)
        })();
        result(outcome)
    }

    pub fn ui_describe(_: Value) -> Option<Value> {
        result(Ok(describe(&settings("default"))))
    }

    pub fn ui_invoke_action(args: Value) -> Option<Value> {
        let call = args.get("call").unwrap_or(&args);
        if str_of(call, "action") != "test_connection" {
            return api_key_only(args);
        }
        let target_id = call
            .get("inputs")
            .and_then(|v| v.get("provider_id"))
            .or_else(|| call.get("provider_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("openai");
        let Some(reply) = models(json!({ "provider-id": target_id, "cred": {} })) else {
            return result(Err(PluginError::internal("测试连接未返回结果")));
        };
        match zenpie_plugin::unwrap_result(reply) {
            Ok(list) => {
                let count = list.as_array().map_or(0, Vec::len);
                result(Ok(json!({
                    "ok": true,
                    "provider_id": target_id,
                    "models_count": count,
                    "message": format!("Connected to {target_id} ({count} models available)."),
                })))
            }
            Err(e) => result(Err(e)),
        }
    }
}

#[cfg(target_arch = "wasm32")]
use wasm::{call, list_providers, models, ui_describe, ui_invoke_action};

#[cfg(not(target_arch = "wasm32"))]
fn ui_invoke_action(_: Value) -> Option<Value> {
    None
}

#[cfg(not(target_arch = "wasm32"))]
fn list_providers(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn models(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn call(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn ui_describe(_: Value) -> Option<Value> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use zenpie_plugins_kit::{EMBEDDINGS_PATH, RERANK_PATH, SYSTEMONE_PATH, header_value};

    #[test]
    fn builtin_and_custom_instances() {
        let defaults = instances(&json!({}));
        assert_eq!(
            defaults.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
            ["openai", "anthropic", "gemini"]
        );
        let s = json!({"instances": {"deepseek": {"kind": "openai", "base_url": "https://api.deepseek.com/"}, "claude": {"kind": "anthropic"}}});
        let ds = instance(&s, "deepseek").expect("deepseek");
        let ui: zenpie_decl::PluginUiDescribe =
            serde_json::from_value(describe(&s)).expect("zenpie-decl 1.1 envelope");
        zenpie_decl::validate_config_schema(ui.config_schema.as_ref().expect("schema"))
            .expect("valid schema");
        zenpie_decl::validate_actions(&ui.actions).expect("valid actions");
        zenpie_decl::validate_status_view(ui.status.as_ref().expect("status"))
            .expect("valid status");
        assert_eq!(
            ds.upstream_url("/v1/chat/completions"),
            "https://api.deepseek.com/v1/chat/completions"
        );
        assert_eq!(
            instance(&s, "claude").expect("claude").base_url,
            "https://api.anthropic.com"
        );
        assert!(
            instance(&s, "openai").is_err(),
            "配置了 instances 后只认配置的"
        );
        let g = builtin("gemini").expect("gemini");
        assert_eq!(g.protocols(), ["gemini", "openai"]);
        assert_eq!(
            g.upstream_url("/v1/chat/completions"),
            "https://generativelanguage.googleapis.com/v1beta/openai/chat/completions"
        );
        assert_eq!(
            g.upstream_url("/v1beta/models/gemini-2.5-pro:generateContent"),
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:generateContent"
        );
        assert_eq!(
            g.upstream_url("/v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse"),
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse"
        );
        let custom_g = Instance {
            id: "gemini".into(),
            kind: "gemini".into(),
            base_url: "http://127.0.0.1:9999/gm".into(),
        };
        assert_eq!(
            custom_g.upstream_url("/v1beta/models/gemini-2.5-pro:generateContent"),
            "http://127.0.0.1:9999/gm/v1beta/models/gemini-2.5-pro:generateContent"
        );
        assert_eq!(
            custom_g.upstream_url("/v1/chat/completions"),
            "http://127.0.0.1:9999/gm/v1/chat/completions"
        );
    }

    #[test]
    fn auth_headers_replace_client_credentials() {
        let client = json!([
            header("Authorization", "Bearer zpk_gateway_key"),
            header("x-goog-api-key", "zpk_gateway_key"),
            header("content-type", "application/json"),
            header("User-Agent", "claude-cli/2.1.0 (external, cli)"),
            header("x-goog-api-client", "genai-js/0.24.0")
        ]);
        let oa = builtin("openai")
            .expect("openai")
            .auth_headers(&client, "sk-up");
        let oa = Value::Array(oa);
        assert_eq!(
            header_value(&oa, "authorization").as_deref(),
            Some("Bearer sk-up"),
            "网关 Key 不得透传上游"
        );
        assert!(header_value(&oa, "x-goog-api-key").is_none());
        assert_eq!(
            header_value(&oa, "user-agent").as_deref(),
            Some("claude-cli/2.1.0 (external, cli)"),
            "原生 Agent 的 User-Agent 必须原样透传"
        );
        assert_eq!(
            header_value(&oa, "content-type").as_deref(),
            Some("application/json")
        );
        let an = Value::Array(
            builtin("anthropic")
                .expect("anthropic")
                .auth_headers(&client, "sk-ant"),
        );
        assert_eq!(header_value(&an, "x-api-key").as_deref(), Some("sk-ant"));
        assert!(header_value(&an, "authorization").is_none());
        assert_eq!(
            header_value(&an, "user-agent").as_deref(),
            Some("claude-cli/2.1.0 (external, cli)")
        );
        assert_eq!(
            header_value(&an, "anthropic-version").as_deref(),
            Some("2023-06-01")
        );
        assert_eq!(builtin("anthropic").expect("a").protocol(), "anthropic");

        // Gemini 原生路径用 x-goog-api-key，且透传原生 User-Agent 与 x-goog-api-client
        let gm = Value::Array(builtin("gemini").expect("gemini").auth_headers_for_path(
            &client,
            "AIza-upstream",
            "/v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse",
        ));
        assert_eq!(
            header_value(&gm, "x-goog-api-key").as_deref(),
            Some("AIza-upstream")
        );
        assert!(header_value(&gm, "authorization").is_none());
        assert_eq!(
            header_value(&gm, "user-agent").as_deref(),
            Some("claude-cli/2.1.0 (external, cli)")
        );
        assert_eq!(
            header_value(&gm, "x-goog-api-client").as_deref(),
            Some("genai-js/0.24.0")
        );

        // Gemini OpenAI 兼容路径继续用 Bearer
        let gm_oa = Value::Array(builtin("gemini").expect("gemini").auth_headers_for_path(
            &client,
            "AIza-upstream",
            "/v1/chat/completions",
        ));
        assert_eq!(
            header_value(&gm_oa, "authorization").as_deref(),
            Some("Bearer AIza-upstream")
        );
        assert!(header_value(&gm_oa, "x-goog-api-key").is_none());
    }

    #[test]
    fn parse_models_handles_openai_anthropic_and_gemini_variants() {
        let oa = builtin("openai").expect("openai");
        assert_eq!(oa.models_request_path(), "/v1/models");
        let oa_models = parse_models_response(
            &oa,
            &json!({
                "data": [
                    {"id": "gpt-5.2", "owned_by": "openai"},
                    {"id": "text-embedding-3-large"},
                    {"id": "whisper-1"},
                    {"id": "gpt-5.2"}
                ]
            }),
        )
        .expect("openai models");
        assert_eq!(oa_models.len(), 2);
        assert_eq!(oa_models[0]["id"], "gpt-5.2");
        assert_eq!(oa_models[0]["protocols"], json!(["openai"]));
        assert_eq!(oa_models[1]["id"], "text-embedding-3-large");
        assert_eq!(oa_models[1]["protocols"], json!(["embeddings"]));
        assert_eq!(oa_models[1]["supported_apis"], json!(["embeddings"]));

        let an = builtin("anthropic").expect("anthropic");
        let an_models = parse_models_response(
            &an,
            &json!({
                "data": [
                    {"id": "claude-sonnet-4-6", "display_name": "Claude Sonnet 4.6"}
                ]
            }),
        )
        .expect("anthropic models");
        assert_eq!(an_models[0]["name"], "Claude Sonnet 4.6");
        assert_eq!(an_models[0]["protocols"], json!(["anthropic"]));

        // Gemini OpenAI-compat strips leading models/ and preserves embedding models as passthrough
        let gm = builtin("gemini").expect("gemini");
        assert_eq!(gm.models_request_path(), "/v1/models");
        let gm_oa_models = parse_models_response(
            &gm,
            &json!({
                "data": [
                    {"id": "models/gemini-2.5-pro"},
                    {"id": "models/text-embedding-004"}
                ]
            }),
        )
        .expect("gemini openai-compat");
        assert_eq!(gm_oa_models.len(), 2);
        assert_eq!(gm_oa_models[0]["id"], "gemini-2.5-pro");
        assert_eq!(gm_oa_models[0]["protocols"], json!(["gemini", "openai"]));
        assert_eq!(gm_oa_models[1]["id"], "text-embedding-004");
        assert_eq!(gm_oa_models[1]["protocols"], json!(["embeddings"]));

        // Gemini native base_url uses /v1beta/models + x-goog-api-key and parses {"models": [...]}
        let gm_native = Instance {
            id: "gemini".into(),
            kind: "gemini".into(),
            base_url: "https://generativelanguage.googleapis.com".into(),
        };
        assert_eq!(gm_native.models_request_path(), "/v1beta/models");
        let hdrs = Value::Array(gm_native.auth_headers_for_path(
            &Value::Null,
            "AIza-test",
            gm_native.models_request_path(),
        ));
        assert_eq!(
            header_value(&hdrs, "x-goog-api-key").as_deref(),
            Some("AIza-test")
        );
        let native_models = parse_models_response(
            &gm_native,
            &json!({
                "models": [
                    {
                        "name": "models/gemini-3-pro",
                        "displayName": "Gemini 3 Pro",
                        "inputTokenLimit": 1048576,
                        "outputTokenLimit": 65536,
                        "supportedGenerationMethods": ["generateContent", "streamGenerateContent"]
                    },
                    {
                        "name": "models/embedding-001",
                        "supportedGenerationMethods": ["embedContent"]
                    }
                ]
            }),
        )
        .expect("gemini native");
        assert_eq!(native_models.len(), 1);
        assert_eq!(native_models[0]["id"], "gemini-3-pro");
        assert_eq!(native_models[0]["name"], "Gemini 3 Pro");
        assert_eq!(
            native_models[0]["limit"],
            json!({"context": 1048576, "output": 65536})
        );
    }

    #[test]
    fn preserves_reasoning_efforts_across_openai_anthropic_and_gemini() {
        let oa = builtin("openai").expect("openai");
        let oa_models = parse_models_response(
            &oa,
            &json!({
                "data": [
                    {
                        "id": "o3",
                        "supported_reasoning_efforts": ["Low", "medium", "high"],
                        "default_reasoning_effort": "Medium"
                    },
                    {"id": "gpt-4o-mini"}
                ]
            }),
        )
        .expect("openai");
        assert_eq!(
            oa_models[0]["reasoning_efforts"],
            json!(["low", "medium", "high"])
        );
        assert_eq!(oa_models[0]["default_reasoning_effort"], json!("medium"));
        assert!(oa_models[1].get("reasoning_efforts").is_none());

        let gm_native = Instance {
            id: "gemini".into(),
            kind: "gemini".into(),
            base_url: "https://generativelanguage.googleapis.com".into(),
        };
        let gm_models = parse_models_response(
            &gm_native,
            &json!({
                "models": [
                    {
                        "name": "models/gemini-2.5-pro",
                        "displayName": "Gemini 2.5 Pro",
                        "thinking": true,
                        "supportedGenerationMethods": ["generateContent"]
                    },
                    {
                        "name": "models/gemini-2.0-flash",
                        "displayName": "Gemini 2.0 Flash",
                        "thinking": false,
                        "supportedGenerationMethods": ["generateContent"]
                    }
                ]
            }),
        )
        .expect("gemini");
        assert_eq!(
            gm_models[0]["reasoning_efforts"],
            json!(["low", "medium", "high", "max"])
        );
        assert_eq!(gm_models[0]["capabilities"]["reasoning"], json!(true));
        assert!(gm_models[1].get("reasoning_efforts").is_none());

        // Official /v1/models without explicit reasoning_efforts still infers known reasoning models.
        let inferred_oa = parse_models_response(
            &oa,
            &json!({
                "data": [
                    {"id": "gpt-5.4"},
                    {"id": "gpt-6-sol"},
                    {"id": "gpt-5-pro"},
                    {"id": "gpt-4.1"}
                ]
            }),
        )
        .expect("inferred openai");
        assert_eq!(
            inferred_oa[0]["reasoning_efforts"],
            json!(["none", "low", "medium", "high", "xhigh"])
        );
        assert_eq!(
            inferred_oa[1]["reasoning_efforts"],
            json!(["none", "low", "medium", "high", "xhigh", "max"])
        );
        assert_eq!(inferred_oa[2]["reasoning_efforts"], json!(["high"]));
        assert!(inferred_oa[3].get("reasoning_efforts").is_none());
        assert_eq!(inferred_oa[3]["capabilities"]["reasoning"], json!(false));

        let ant = builtin("anthropic").expect("anthropic");
        let inferred_ant = parse_models_response(
            &ant,
            &json!({
                "data": [
                    {"id": "claude-opus-4-7"},
                    {"id": "claude-sonnet-4-6"}
                ]
            }),
        )
        .expect("inferred anthropic");
        assert_eq!(
            inferred_ant[0]["reasoning_efforts"],
            json!(["low", "medium", "high", "xhigh", "max"])
        );
        assert_eq!(
            inferred_ant[1]["reasoning_efforts"],
            json!(["low", "medium", "high", "max"])
        );
    }

    #[test]
    fn passthrough_paths_and_model_metadata_are_preserved() {
        let oa = builtin("openai").expect("openai");
        let gm = builtin("gemini").expect("gemini");
        let custom = Instance {
            id: "vllm".into(),
            kind: "openai".into(),
            base_url: "http://127.0.0.1:8000/".into(),
        };
        for path in [EMBEDDINGS_PATH, RERANK_PATH, SYSTEMONE_PATH] {
            assert_eq!(
                oa.upstream_url(path),
                format!("https://api.openai.com{path}")
            );
            assert_eq!(
                custom.upstream_url(path),
                format!("http://127.0.0.1:8000{path}")
            );
            let hdrs = Value::Array(oa.auth_headers_for_path(
                &json!([
                    header("x-api-key", "zpk_gateway_key"),
                    header("content-type", "application/json")
                ]),
                "sk-upstream",
                path,
            ));
            assert_eq!(
                header_value(&hdrs, "authorization").as_deref(),
                Some("Bearer sk-upstream")
            );
            assert!(header_value(&hdrs, "x-api-key").is_none());
        }
        assert_eq!(
            gm.upstream_url(EMBEDDINGS_PATH),
            "https://generativelanguage.googleapis.com/v1beta/openai/embeddings"
        );
        assert_eq!(
            gm.upstream_url(RERANK_PATH),
            "https://generativelanguage.googleapis.com/v1beta/openai/rerank"
        );
        assert_eq!(
            gm.upstream_url(SYSTEMONE_PATH),
            "https://generativelanguage.googleapis.com/v1beta/openai/systemone"
        );

        let models = parse_models_response(
            &custom,
            &json!({
                "data": [
                    {
                        "id": "jina-embeddings-v3",
                        "supported_apis": ["embeddings"]
                    },
                    {
                        "id": "bge-reranker-v2-m3",
                        "supported_apis": ["rerank"],
                        "thinking": true
                    },
                    {
                        "id": "typesafe-judge-1",
                        "supported_apis": ["decisions"]
                    },
                    {
                        "id": "explicit-systemone",
                        "protocols": ["systemone"]
                    },
                    {
                        "id": "hybrid-chat-embed",
                        "supported_apis": ["chat.completions", "responses", "embeddings"]
                    }
                ]
            }),
        )
        .expect("custom models");

        assert_eq!(models.len(), 5);
        assert_eq!(models[0]["id"], "jina-embeddings-v3");
        assert_eq!(models[0]["protocols"], json!(["embeddings"]));
        assert_eq!(models[0]["supported_apis"], json!(["embeddings"]));

        assert_eq!(models[1]["id"], "bge-reranker-v2-m3");
        assert_eq!(models[1]["protocols"], json!(["rerank"]));
        assert_eq!(models[1]["supported_apis"], json!(["rerank"]));
        assert!(models[1].get("reasoning_efforts").is_none());

        assert_eq!(models[2]["id"], "typesafe-judge-1");
        assert_eq!(models[2]["protocols"], json!(["systemone"]));
        assert_eq!(models[2]["supported_apis"], json!(["decisions"]));

        assert_eq!(models[3]["id"], "explicit-systemone");
        assert_eq!(models[3]["protocols"], json!(["systemone"]));
        assert_eq!(models[3]["supported_apis"], json!(["systemone"]));

        assert_eq!(models[4]["id"], "hybrid-chat-embed");
        assert_eq!(
            models[4]["protocols"],
            json!(["openai", "openai_responses", "embeddings"])
        );
        assert_eq!(
            models[4]["supported_apis"],
            json!(["chat.completions", "responses", "embeddings"])
        );
    }

    #[test]
    fn infer_web_search_capabilities_per_host_and_quirks() {
        let mk = |id: &str, kind: &str, base_url: &str| Instance {
            id: id.into(),
            kind: kind.into(),
            base_url: base_url.into(),
        };
        let ds = parse_models_response(
            &mk("deepseek", "openai", "https://api.deepseek.com"),
            &json!({"data": [{"id": "deepseek-v4.1-flash"}]}),
        )
        .unwrap();
        assert_eq!(
            ds[0]["web_search"],
            json!({
                "protocols": ["anthropic", "openai_responses"],
                "with_function_tools": true,
                "quirks": ["deepseek_native_web_tools"]
            })
        );

        let xai = parse_models_response(
            &mk("xai", "openai", "https://api.x.ai/v1"),
            &json!({"data": [{"id": "grok-4"}]}),
        )
        .unwrap();
        assert_eq!(
            xai[0]["web_search"]["quirks"],
            json!(["omit_include_sources"])
        );

        let ark = parse_models_response(
            &mk("ark", "openai", "https://ark.cn-beijing.volces.com/api/v3"),
            &json!({"data": [{"id": "doubao-seed-2.0"}]}),
        )
        .unwrap();
        assert_eq!(ark[0]["web_search"]["quirks"], json!(["ark_minimal_tool"]));

        let or = parse_models_response(
            &mk("openrouter", "openai", "https://openrouter.ai/api/v1"),
            &json!({"data": [{"id": "openai/gpt-4o"}]}),
        )
        .unwrap();
        assert_eq!(or[0]["web_search"]["protocols"], json!(["openai_chat"]));
        assert_eq!(
            or[0]["web_search"]["quirks"],
            json!(["openrouter_web_plugin"])
        );

        let gm = parse_models_response(
            &mk(
                "gemini",
                "gemini",
                "https://generativelanguage.googleapis.com/v1beta/openai",
            ),
            &json!({
                "models": [
                    {"name": "models/gemini-2.5-pro", "supportedGenerationMethods": ["generateContent"]},
                    {"name": "models/gemini-2.5-flash-image", "supportedGenerationMethods": ["generateContent"]}
                ]
            }),
        )
        .unwrap();
        assert_eq!(gm[0]["web_search"]["protocols"], json!(["gemini"]));
        assert_eq!(gm[0]["web_search"]["with_function_tools"], json!(false));
        assert_eq!(gm[1]["web_search"]["protocols"], json!([]));

        let relay = parse_models_response(
            &mk("relay", "openai", "https://custom-relay.example.com/v1"),
            &json!({"data": [{"id": "claude-sonnet-4-6"}]}),
        )
        .unwrap();
        assert!(relay[0].get("web_search").is_none());
    }
}
