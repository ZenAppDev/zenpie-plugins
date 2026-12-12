//! ZenMux 模型目录合并、协议推荐与元数据归一化（与 `magpie-zenmux` 的
//! `catalog.mjs` / `models.mjs` / `request-routing.mjs` / `configuration.mjs` 对齐）。
//!
//! 合并两个位于 `zenmux.ai` 上的接口：
//! 1. `GET https://zenmux.ai/api/v1/models`（推理目录）
//! 2. `GET https://zenmux.ai/api/frontend/model/available/list`（前端详情：提供各端点的 `suitable_api`、
//!    `max_completion_tokens`、`supports_reasoning`、扁平/可变单价，以及只出现在详情里的 Gemini 图像对话模型）
//!
//! 当详情接口不可用时平滑退化为仅基于 `/api/v1/models` 输出，不中断模型发现。

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;
use zenpie_plugins_kit::{
    canonical_supported_api, extract_model_protocols_and_apis, is_passthrough_protocol,
    normalize_catalog_protocol,
};

use crate::media::{
    classify_media_model, is_gemini_multimodal_image_model, resolve_output_modalities,
    write_output_modalities,
};
use crate::pricing::{FlatPrices, model_cost, parse_flat_price};
use crate::{BUILDER, PAYG, Plan};

/// 本插件支持的规范协议顺序（对话协议 + 透传协议）。
const SERVED_PROTOCOL_ORDER: &[&str] = &[
    "openai",
    "openai_responses",
    "anthropic",
    "gemini",
    "embeddings",
    "rerank",
    "systemone",
];

const INPUT_MODALITIES: &[&str] = &["text", "image", "audio", "video", "file"];
const DEFAULT_CONTEXT_LIMIT: u64 = 32_768;
const DEFAULT_OUTPUT_LIMIT: u64 = 4_096;

/// 校验 ZenMux 模型 ID（`vendor/model`，无空白、vendor 不含 `/`）。
pub fn is_model_id(value: &str) -> bool {
    let Some((vendor, model)) = value.split_once('/') else {
        return false;
    };
    !vendor.is_empty()
        && !model.is_empty()
        && !vendor.chars().any(char::is_whitespace)
        && !model.chars().any(char::is_whitespace)
}

/// 从插件模块设置解析该计费方式可选的模型白名单（与 `magpie-zenmux/src/configuration.mjs` 对齐）。
///
/// 支持 `{"builder": {"models": [...]}, "payg": {"models": [...]}}`，亦兼容以完整 provider id
/// （`"zenmux-builder"` / `"zenmux-payg"`）作为键。未配置时返回 `Ok(None)`（不过滤）。
pub fn parse_allowlist(settings: &Value, plan: &Plan) -> Result<Option<Vec<String>>, PluginError> {
    let Some(obj) = settings.as_object() else {
        if settings.is_null() {
            return Ok(None);
        }
        return Err(PluginError::invalid_input(
            "provider-zenmux 设置必须是 JSON 对象",
        ));
    };
    let short_key = if plan.id == BUILDER.id {
        "builder"
    } else {
        "payg"
    };
    let section = obj.get(short_key).or_else(|| obj.get(plan.id));
    let Some(section) = section else {
        return Ok(None);
    };
    let Some(section_obj) = section.as_object() else {
        return Err(PluginError::invalid_input(format!(
            "`{short_key}` 设置必须是 JSON 对象"
        )));
    };
    let Some(models_val) = section_obj.get("models") else {
        return Ok(None);
    };
    if models_val.is_null() {
        return Ok(None);
    }
    let Some(arr) = models_val.as_array() else {
        return Err(PluginError::invalid_input(
            "`models` 必须是 `vendor/model` 字符串数组",
        ));
    };
    let mut allowlist = Vec::with_capacity(arr.len());
    for entry in arr {
        let Some(id) = entry.as_str().filter(|s| is_model_id(s)) else {
            return Err(PluginError::invalid_input(
                "`models` 里的每一项都必须是合法的 `vendor/model` ID",
            ));
        };
        allowlist.push(id.to_string());
    }
    Ok(Some(allowlist))
}

/// 按模型家族命名规律推断首选 ZenMux API（与 `magpie-zenmux/src/request-routing.mjs` 对齐）：
///
/// - `google/gemini-*` → `gemini`
/// - `anthropic/claude-*` 或 `minimax/minimax-m{N}`（`N >= 3`）→ `messages`
/// - `openai/(gpt|chatgpt|codex|chat)-*` 或 `openai/o{N}`（后接 `.`、`-` 或结尾）→ `responses`
/// - 其它（含国产开源模型、`google/gemma-*` 等）→ `chat.completions`
pub fn family_preferred_api(model_id: &str) -> &'static str {
    let lower = model_id.to_ascii_lowercase();
    if lower.starts_with("google/gemini-") {
        return "gemini";
    }
    if lower.starts_with("anthropic/claude-") || is_minimax_m3_or_newer(&lower) {
        return "messages";
    }
    if is_openai_responses_family(&lower) {
        return "responses";
    }
    "chat.completions"
}

fn is_minimax_m3_or_newer(lower: &str) -> bool {
    let Some(rest) = lower.strip_prefix("minimax/minimax-m") else {
        return false;
    };
    let digits_len = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits_len == 0 {
        return false;
    }
    let after = rest.as_bytes().get(digits_len).copied();
    if !matches!(after, None | Some(b'.' | b'-')) {
        return false;
    }
    rest[..digits_len]
        .parse::<u32>()
        .is_ok_and(|major| major >= 3)
}

fn is_openai_responses_family(lower: &str) -> bool {
    let Some(rest) = lower.strip_prefix("openai/") else {
        return false;
    };
    for prefix in ["gpt-", "chatgpt-", "codex-", "chat-"] {
        if rest.starts_with(prefix) {
            return true;
        }
    }
    if let Some(after_o) = rest.strip_prefix('o') {
        let digits_len = after_o.bytes().take_while(u8::is_ascii_digit).count();
        if digits_len > 0 {
            let after = after_o.as_bytes().get(digits_len).copied();
            return matches!(after, None | Some(b'.' | b'-'));
        }
    }
    false
}

/// ZenMux `suitable_api` 标识 → ZenPie 网关协议名（兼容对话与透传协议别名）。
pub fn api_to_protocol(api: &str) -> Option<&'static str> {
    normalize_catalog_protocol(api)
}

fn is_served_api(api: &str) -> bool {
    api_to_protocol(api).is_some()
}

/// 在模型声明支持的 `supported_apis` 中按家族偏好挑选最终推荐的 ZenMux API。
///
/// 若 `supported_apis` 为空（详情接口不可用或模型未附端点），返回家族默认推荐；
/// 若 `supported_apis` 非空但完全不包含任何本插件支持的 API，返回 `None`（由调用方跳过）。
pub fn select_preferred_api(
    model_id: &str,
    supported_apis: Option<&[String]>,
) -> Option<&'static str> {
    let preferred = family_preferred_api(model_id);
    let Some(apis) = supported_apis else {
        return Some(preferred);
    };
    let candidates = [
        preferred,
        "chat.completions",
        "responses",
        "messages",
        "gemini",
        "embeddings",
        "rerank",
        "systemone",
    ];
    candidates.into_iter().find(|&cand| {
        apis.iter()
            .any(|a| canonical_supported_api(a) == Some(cand))
    })
}

/// 从 `supported_apis` 推导去重、固定顺序的 ZenPie 协议列表。
pub fn protocols_for_apis(supported_apis: &[String]) -> Vec<&'static str> {
    let mut out = Vec::new();
    for &proto in SERVED_PROTOCOL_ORDER {
        if supported_apis
            .iter()
            .any(|a| api_to_protocol(a) == Some(proto))
        {
            out.push(proto);
        }
    }
    out
}

fn parse_variable_pricings(endpoint: &Map<String, Value>) -> Vec<Value> {
    match endpoint.get("variable_pricings") {
        Some(Value::Array(arr)) => arr.clone(),
        Some(Value::String(s)) if !s.trim().is_empty() => serde_json::from_str::<Value>(s)
            .ok()
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

use zenpie_plugins_kit::provider::{normalize_efforts, positive_u64};

fn has_modality(list: Option<&Value>, name: &str) -> bool {
    list.and_then(Value::as_array)
        .is_some_and(|arr| arr.iter().any(|m| m.as_str() == Some(name)))
}

/// Whether `model_id` is a known reasoning model whose ZenMux frontend entry occasionally reports
/// `supports_reasoning: null` or `0` (verified live on `deepseek/deepseek-v4-flash` and
/// `openai/gpt-5.1-codex`). Never overrides explicitly non-reasoning models like `gpt-4o-mini`,
/// `chat-latest`, or `*-non-reasoning`.
fn is_known_reasoning_model_override(model_id: &str) -> bool {
    let lower = model_id.trim().to_ascii_lowercase();
    if lower.contains("non-reasoning") || lower.ends_with("-chat") || lower.contains("-chat-latest")
    {
        return false;
    }
    let bare = lower.rsplit_once('/').map_or(lower.as_str(), |(_, b)| b);
    bare.starts_with("deepseek-v4")
        || bare.starts_with("deepseek-r1")
        || bare.starts_with("deepseek-reasoner")
        || (bare.starts_with("gpt-5") && bare.contains("-codex"))
}

/// Whether `supported_parameters` (comma-separated string or array) advertises a reasoning control.
fn supported_parameters_has_reasoning(val: Option<&Value>) -> bool {
    let check = |tok: &str| {
        matches!(
            tok.trim().to_ascii_lowercase().as_str(),
            "reasoning" | "reasoning_effort" | "thinking" | "enable_thinking" | "thinking_budget"
        )
    };
    match val {
        Some(Value::String(s)) => s.split(',').any(check),
        Some(Value::Array(arr)) => arr.iter().filter_map(Value::as_str).any(check),
        _ => false,
    }
}

/// Whether `frontend_config` (JSON object or JSON-encoded string) declares `anthropicThinkingMode`.
fn frontend_config_has_thinking(val: Option<&Value>) -> bool {
    let check_obj = |obj: &Map<String, Value>| {
        obj.get("anthropicThinkingMode")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
    };
    match val {
        Some(Value::Object(obj)) => check_obj(obj),
        Some(Value::String(s)) if !s.trim().is_empty() => serde_json::from_str::<Value>(s)
            .ok()
            .and_then(|v| v.as_object().map(check_obj))
            .unwrap_or(false),
        _ => false,
    }
}

struct DetailOverlay {
    defaults: Map<String, Value>,
    supported_apis: Vec<String>,
    /// Native web-search protocols parsed strictly from `endpoints[].adapters[].builtin_tools`
    /// (NEVER from `pricing_web_search`, which is non-zero even on models without native search).
    web_search_protocols: Vec<String>,
    /// Whether the frontend detail endpoint explicitly had `endpoints[]` present so empty
    /// `web_search_protocols` is an authoritative "no native search" signal.
    has_endpoints_meta: bool,
    flat_prices: FlatPrices,
    variable_pricings: Vec<Value>,
}

/// Normalize a ZenMux adapter API token into ZenPie canonical chat protocol name.
fn canonical_web_search_protocol(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "messages" | "anthropic" | "anthropic_messages" => Some("anthropic"),
        "responses" | "openai_responses" | "openai-responses" => Some("openai_responses"),
        "chat.completions" | "chat_completions" | "openai" | "openai_chat" | "openai-chat" => {
            Some("openai_chat")
        }
        "gemini" | "google" | "google_gemini" => Some("gemini"),
        _ => None,
    }
}

/// Extract canonical protocols advertising `web_search` from a single ZenMux endpoint's `adapters`.
///
/// Supports both array (`adapters: [{ api/protocol/type, builtin_tools: [...] }]`) and object map
/// (`adapters: { "messages": { builtin_tools: [...] } }`), and both prefixed (`"messages:web_search"`)
/// and bare (`"web_search"`) tool entries. Never reads `pricing_web_search`.
fn collect_endpoint_web_search_protocols(
    ep_obj: &Map<String, Value>,
    seen: &mut BTreeSet<String>,
    out: &mut Vec<String>,
) {
    let mut record_tools = |adapter_api: Option<&str>, tools_val: Option<&Value>| {
        let mut tokens: Vec<&str> = Vec::new();
        match tools_val {
            Some(Value::Array(arr)) => {
                for item in arr {
                    if let Some(s) = item.as_str() {
                        tokens.push(s);
                    } else if let Some(s) = item
                        .get("type")
                        .or_else(|| item.get("name"))
                        .and_then(Value::as_str)
                    {
                        tokens.push(s);
                    }
                }
            }
            Some(Value::String(s)) => {
                for part in s.split(',') {
                    tokens.push(part);
                }
            }
            _ => {}
        }
        for raw in tokens {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some((api_part, tool_part)) = trimmed.split_once(':') {
                if tool_part.trim().eq_ignore_ascii_case("web_search")
                    && let Some(proto) = canonical_web_search_protocol(api_part)
                    && seen.insert(proto.to_string())
                {
                    out.push(proto.to_string());
                }
            } else if trimmed.eq_ignore_ascii_case("web_search")
                && let Some(api) = adapter_api
                && let Some(proto) = canonical_web_search_protocol(api)
                && seen.insert(proto.to_string())
            {
                out.push(proto.to_string());
            }
        }
    };

    match ep_obj.get("adapters") {
        Some(Value::Array(adapters)) => {
            for ad in adapters {
                let Some(ad_obj) = ad.as_object() else {
                    continue;
                };
                let api = ad_obj
                    .get("api")
                    .or_else(|| ad_obj.get("adapter"))
                    .or_else(|| ad_obj.get("protocol"))
                    .or_else(|| ad_obj.get("type"))
                    .or_else(|| ad_obj.get("suitable_api"))
                    .and_then(Value::as_str);
                record_tools(api, ad_obj.get("builtin_tools"));
            }
        }
        Some(Value::Object(adapters)) => {
            for (api_key, ad) in adapters {
                if let Some(ad_obj) = ad.as_object() {
                    record_tools(Some(api_key.as_str()), ad_obj.get("builtin_tools"));
                } else {
                    record_tools(Some(api_key.as_str()), Some(ad));
                }
            }
        }
        _ => {}
    }
}

fn extract_details(details_body: &Value) -> BTreeMap<String, DetailOverlay> {
    let mut map = BTreeMap::new();
    let Some(items) = details_body.get("data").and_then(Value::as_array) else {
        return map;
    };
    for detail in items {
        let Some(obj) = detail.as_object() else {
            continue;
        };
        let Some(slug) = obj.get("slug").and_then(Value::as_str) else {
            continue;
        };
        if !is_model_id(slug) {
            continue;
        }
        let mut defaults = Map::new();
        defaults.insert("id".into(), json!(slug));
        if let Some(name) = obj.get("name").and_then(Value::as_str)
            && !name.trim().is_empty()
        {
            defaults.insert("display_name".into(), json!(name));
        }
        if let Some(v) = obj.get("input_modalities").filter(|v| v.is_array()) {
            defaults.insert("input_modalities".into(), v.clone());
        }
        if let Some(v) = obj
            .get("output_modalities")
            .or_else(|| {
                obj.get("architecture")
                    .and_then(|a| a.get("output_modalities"))
            })
            .or_else(|| obj.get("modalities").and_then(|m| m.get("output")))
            .filter(|v| v.is_array())
        {
            defaults.insert("output_modalities".into(), v.clone());
        }
        if let Some(v) = obj
            .get("category")
            .or_else(|| obj.get("type"))
            .filter(|v| v.is_string())
        {
            defaults.insert("category".into(), v.clone());
        }
        if let Some(v) = obj.get("context_length").filter(|v| v.is_u64()) {
            defaults.insert("context_length".into(), v.clone());
        }
        if let Some(v) = obj.get("max_completion_tokens").filter(|v| v.is_u64()) {
            defaults.insert("max_tokens".into(), v.clone());
        }
        let explicit_sr = obj.get("supports_reasoning").and_then(Value::as_i64);
        let reasoning = explicit_sr.is_some_and(|n| n > 0)
            || frontend_config_has_thinking(obj.get("frontend_config"))
            || is_known_reasoning_model_override(slug)
            || (explicit_sr.is_none()
                && supported_parameters_has_reasoning(obj.get("supported_parameters")));
        defaults.insert("capabilities".into(), json!({"reasoning": reasoning}));
        let explicit_efforts = normalize_efforts(
            obj.get("reasoning_efforts")
                .or_else(|| obj.get("supported_reasoning_efforts")),
        );
        if !explicit_efforts.is_empty() {
            defaults.insert("reasoning_efforts".into(), json!(explicit_efforts));
        }
        if let Some(default_effort) = obj
            .get("default_reasoning_effort")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
        {
            defaults.insert("default_reasoning_effort".into(), json!(default_effort));
        }

        let mut seen_apis = BTreeSet::new();
        let mut supported_apis = Vec::new();
        let mut seen_ws_protos = BTreeSet::new();
        let mut web_search_protocols = Vec::new();
        let mut has_endpoints_meta = false;
        let mut variable_pricings = Vec::new();
        if let Some(endpoints) = obj.get("endpoints").and_then(Value::as_array) {
            has_endpoints_meta = !endpoints.is_empty();
            for ep in endpoints {
                let Some(ep_obj) = ep.as_object() else {
                    continue;
                };
                if let Some(raw) = ep_obj.get("suitable_api").and_then(Value::as_str) {
                    for api in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                        if seen_apis.insert(api.to_string()) {
                            supported_apis.push(api.to_string());
                        }
                    }
                }
                collect_endpoint_web_search_protocols(
                    ep_obj,
                    &mut seen_ws_protos,
                    &mut web_search_protocols,
                );
                variable_pricings.extend(parse_variable_pricings(ep_obj));
            }
        }

        let flat_prices = FlatPrices {
            prompt: parse_flat_price(obj.get("pricing_prompt")),
            completion: parse_flat_price(obj.get("pricing_completion")),
            cache_read: parse_flat_price(obj.get("pricing_input_cache_read")),
            cache_write: parse_flat_price(obj.get("pricing_input_cache_write")),
        };

        map.insert(
            slug.to_string(),
            DetailOverlay {
                defaults,
                supported_apis,
                web_search_protocols,
                has_endpoints_meta,
                flat_prices,
                variable_pricings,
            },
        );
    }
    map
}

/// 合并 `/api/v1/models` 与可选的 `/api/frontend/model/available/list`，输出本插件可服务的模型目录。
///
/// - 保留 `/api/v1/models` 原始字段，`/api/v1/models` 同名字段优先于前端详情；
/// - 保留对话模型、透传模型（`embeddings` / `rerank` / `systemone`）与生图/生视频模型（含多模态生图）；
/// - 为每个模型附加 `preferred_api`、`preferred_protocol`、`limit`、归一化 `capabilities`（含 `output_modalities` 与 `output`），
///   有详情时附加 `supported_apis` 与 `protocols`；
/// - PAYG 按 `pricing.rs` 规则附加 `cost`，Builder Plan 不输出单价。
pub fn catalog_models(
    models_body: &Value,
    details_body: Option<&Value>,
    plan: &Plan,
    allowlist: Option<&[String]>,
) -> Vec<Value> {
    if allowlist.is_some_and(<[String]>::is_empty) {
        return Vec::new();
    }
    let allowed: Option<BTreeSet<&str>> =
        allowlist.map(|list| list.iter().map(String::as_str).collect());

    // 保持 `/api/v1/models` 的原始顺序，再追加仅在前端详情里出现的模型（如 Gemini 图像对话模型）
    let mut order: Vec<String> = Vec::new();
    let mut by_id: BTreeMap<String, Map<String, Value>> = BTreeMap::new();
    if let Some(items) = models_body.get("data").and_then(Value::as_array) {
        for item in items {
            let Some(obj) = item.as_object() else {
                continue;
            };
            let Some(id) = obj.get("id").and_then(Value::as_str) else {
                continue;
            };
            if !is_model_id(id) {
                continue;
            }
            if !by_id.contains_key(id) {
                order.push(id.to_string());
            }
            by_id.insert(id.to_string(), obj.clone());
        }
    }

    let mut details = details_body.map(extract_details).unwrap_or_default();
    for slug in details.keys() {
        if !by_id.contains_key(slug) {
            order.push(slug.clone());
        }
    }

    let mut out = Vec::new();
    for id in order {
        if let Some(set) = &allowed
            && !set.contains(id.as_str())
        {
            continue;
        }
        let detail = details.remove(&id);
        let mut merged = match (detail.as_ref(), by_id.remove(&id)) {
            (Some(d), Some(base)) => {
                let mut m = d.defaults.clone();
                for (k, v) in base {
                    m.insert(k, v);
                }
                m
            }
            (Some(d), None) => d.defaults.clone(),
            (None, Some(base)) => base,
            (None, None) => continue,
        };

        let detail_apis = detail
            .as_ref()
            .filter(|d| !d.supported_apis.is_empty())
            .map(|d| d.supported_apis.clone());
        let base_apis: Option<Vec<String>> = merged
            .get("supported_apis")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect()
            });
        let explicit_apis = detail_apis.or(base_apis);

        let media_kind = classify_media_model(&id, &merged, explicit_apis.as_deref());

        // 详情或目录明确给了端点列表时，仅保留至少支持一种本插件已接入 API 或媒体模型的条目
        if let Some(apis) = explicit_apis.as_deref()
            && !apis.is_empty()
            && media_kind.is_none()
            && !apis.iter().any(|a| is_served_api(a))
        {
            continue;
        }

        let (mut extracted_protos, extracted_apis) = extract_model_protocols_and_apis(&id, &merged);
        if let Some(apis) = explicit_apis.as_deref() {
            let from_apis: Vec<String> = protocols_for_apis(apis)
                .into_iter()
                .map(str::to_string)
                .collect();
            if !from_apis.is_empty() {
                if from_apis.iter().all(|p| is_passthrough_protocol(p)) {
                    extracted_protos = from_apis;
                } else {
                    for p in from_apis {
                        if !extracted_protos.iter().any(|x| x == &p) {
                            extracted_protos.push(p);
                        }
                    }
                }
            }
        }

        let has_passthrough = extracted_protos.iter().any(|p| is_passthrough_protocol(p));
        let (text_output, image_output, video_output) = resolve_output_modalities(
            &id,
            &merged,
            explicit_apis.as_deref(),
            media_kind,
            has_passthrough,
        );
        let has_served_chat_or_pass = explicit_apis
            .as_deref()
            .is_none_or(|apis| apis.is_empty() || apis.iter().any(|a| is_served_api(a)));
        let pure_media = media_kind.filter(|_| {
            (!text_output && !has_passthrough)
                || (!has_served_chat_or_pass && !is_gemini_multimodal_image_model(&id))
        });
        // 既无 text 输出、既非透传模型、又非生图/生视频模型的条目（如纯音频/TTS）跳过
        if !text_output && !has_passthrough && pure_media.is_none() {
            continue;
        }

        let pure_passthrough = !extracted_protos.is_empty()
            && extracted_protos.iter().all(|p| is_passthrough_protocol(p));

        let served_apis: Option<Vec<String>> = if let Some(kind) = pure_media {
            Some(vec![kind.protocol().to_string()])
        } else {
            match explicit_apis.as_deref() {
                Some(apis) if !apis.is_empty() => {
                    let kept: Vec<String> =
                        apis.iter().filter(|a| is_served_api(a)).cloned().collect();
                    (!kept.is_empty()).then_some(kept)
                }
                _ if pure_passthrough && !extracted_apis.is_empty() => Some(extracted_apis),
                _ => None,
            }
        };

        let (preferred, preferred_proto) = if let Some(kind) = pure_media {
            (kind.protocol(), kind.protocol())
        } else {
            let Some(preferred) = (if pure_passthrough {
                extracted_protos
                    .first()
                    .and_then(|p| canonical_supported_api(p))
            } else {
                select_preferred_api(&id, served_apis.as_deref())
            }) else {
                continue;
            };
            let Some(preferred_proto) = api_to_protocol(preferred) else {
                continue;
            };
            (preferred, preferred_proto)
        };

        // 归一化名称、上下文/输出上限与能力摘要，同时保留原始字段
        if merged
            .get("display_name")
            .and_then(Value::as_str)
            .is_none_or(|s| s.trim().is_empty())
        {
            merged.insert("display_name".into(), json!(id));
        }

        let context = positive_u64(merged.get("context_length"), DEFAULT_CONTEXT_LIMIT);
        let output = positive_u64(merged.get("max_tokens"), DEFAULT_OUTPUT_LIMIT).min(context);
        merged.insert(
            "limit".into(),
            json!({"context": context, "output": output}),
        );

        let existing_caps = merged
            .get("capabilities")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let (reasoning, tool_call) = if pure_passthrough || pure_media.is_some() {
            merged.remove("reasoning_efforts");
            merged.remove("default_reasoning_effort");
            (false, false)
        } else {
            let explicit_efforts = normalize_efforts(
                merged
                    .get("reasoning_efforts")
                    .or_else(|| merged.get("supported_reasoning_efforts"))
                    .or_else(|| existing_caps.get("reasoning_efforts")),
            );
            let reasoning = existing_caps
                .get("reasoning")
                .and_then(Value::as_bool)
                .unwrap_or(false)
                || !explicit_efforts.is_empty()
                || is_known_reasoning_model_override(&id);
            // Only emit `reasoning_efforts` when ZenMux API explicitly supplies them (aligned with
            // `bluenoah1991/magpie-zenmux`). Otherwise omit so the host `models.dev` catalog and
            // maker-aligned resolver stay the single dynamic source of truth without stale hardcodes.
            if !explicit_efforts.is_empty() {
                merged.insert("reasoning_efforts".into(), json!(explicit_efforts));
            }
            if let Some(default_effort) = merged
                .get("default_reasoning_effort")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
            {
                merged.insert("default_reasoning_effort".into(), json!(default_effort));
            }
            let tool_call = if image_output {
                false
            } else {
                existing_caps
                    .get("tool_call")
                    .and_then(Value::as_bool)
                    .unwrap_or(true)
            };
            (reasoning, tool_call)
        };

        let input_arr = merged.get("input_modalities").and_then(Value::as_array);
        let mut input_map = Map::new();
        for &modality in INPUT_MODALITIES {
            let present = match input_arr {
                Some(arr) => arr.iter().any(|m| m.as_str() == Some(modality)),
                None => modality == "text",
            };
            input_map.insert(modality.into(), json!(present));
        }
        let attachment = input_map["image"].as_bool().unwrap_or(false)
            || input_map["file"].as_bool().unwrap_or(false);
        let mut caps = existing_caps;
        caps.insert("reasoning".into(), json!(reasoning));
        caps.insert("tool_call".into(), json!(tool_call));
        caps.insert("attachment".into(), json!(attachment));
        caps.insert("input".into(), Value::Object(input_map));
        write_output_modalities(
            &mut merged,
            &mut caps,
            text_output,
            image_output,
            video_output,
        );
        merged.insert("capabilities".into(), Value::Object(caps));

        if !pure_passthrough
            && pure_media.is_none()
            && let Some(d) = detail.as_ref()
            && (d.has_endpoints_meta || !d.web_search_protocols.is_empty())
        {
            let ws_protocols: Vec<String> = if image_output {
                d.web_search_protocols
                    .iter()
                    .filter(|p| p.as_str() != "gemini")
                    .cloned()
                    .collect()
            } else {
                d.web_search_protocols.clone()
            };
            let with_function_tools = ws_protocols.iter().any(|p| p != "gemini");
            merged.insert(
                "web_search".into(),
                json!({
                    "protocols": ws_protocols,
                    "with_function_tools": with_function_tools,
                    "quirks": [],
                }),
            );
        }

        merged.insert("preferred_api".into(), json!(preferred));
        merged.insert("preferred_protocol".into(), json!(preferred_proto));
        if let Some(kind) = pure_media {
            let p = kind.protocol();
            merged.insert("supported_apis".into(), json!([p]));
            merged.insert("protocols".into(), json!([p]));
            merged.insert(
                "web_search".into(),
                json!({"protocols": [], "with_function_tools": false, "quirks": []}),
            );
        } else if let Some(apis) = &served_apis {
            let protocols = protocols_for_apis(apis);
            merged.insert("supported_apis".into(), json!(apis));
            merged.insert("protocols".into(), json!(protocols));
        } else if !extracted_protos.is_empty() {
            merged.insert("protocols".into(), json!(extracted_protos));
        }

        // Builder Plan 按 Flows 计费不列 token 单价；PAYG 输出归一化单价
        if plan.id == PAYG.id {
            let flat = detail.as_ref().map(|d| &d.flat_prices);
            let variable = detail
                .as_ref()
                .map(|d| d.variable_pricings.as_slice())
                .unwrap_or(&[]);
            if let Some(cost) = model_cost(merged.get("pricings"), flat, variable) {
                merged.insert("cost".into(), cost);
            }
        }

        out.push(Value::Object(merged));
    }

    out
}

/// 仅从 `/api/v1/models` 提取可对话模型（过滤纯透传模型，兼容旧单参调用与单元测试）。
pub fn chat_models(body: &Value) -> Vec<Value> {
    catalog_models(body, None, &BUILDER, None)
        .into_iter()
        .filter(|m| {
            has_modality(m.get("output_modalities"), "text")
                && !m
                    .get("protocols")
                    .and_then(Value::as_array)
                    .is_some_and(|arr| {
                        !arr.is_empty()
                            && arr
                                .iter()
                                .all(|p| p.as_str().is_some_and(is_passthrough_protocol))
                    })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_real_reasoning_efforts_without_faking_non_reasoning_models() {
        let models_body = json!({
            "data": [
                {"id": "anthropic/claude-sonnet-4", "output_modalities": ["text"]},
                {"id": "openai/gpt-5", "output_modalities": ["text"]},
                {"id": "openai/gpt-5.1-codex", "output_modalities": ["text"]},
                {"id": "google/gemini-2.5-pro", "output_modalities": ["text"]},
                {"id": "openai/gpt-4o-mini", "output_modalities": ["text"]},
                {"id": "deepseek/deepseek-v4-flash", "output_modalities": ["text"]},
                {
                    "id": "deepseek/deepseek-r1",
                    "output_modalities": ["text"],
                    "reasoning_efforts": ["low", "high"],
                    "default_reasoning_effort": "high"
                }
            ]
        });
        let details_body = json!({
            "data": [
                {
                    "slug": "anthropic/claude-sonnet-4",
                    "supports_reasoning": 2,
                    "output_modalities": ["text"],
                    "endpoints": [{"suitable_api": "messages"}]
                },
                {
                    "slug": "openai/gpt-5",
                    "supports_reasoning": 2,
                    "output_modalities": ["text"],
                    "endpoints": [{"suitable_api": "responses"}]
                },
                {
                    "slug": "openai/gpt-5.1-codex",
                    "supports_reasoning": 0,
                    "output_modalities": ["text"],
                    "endpoints": [{"suitable_api": "responses,chat.completions"}]
                },
                {
                    "slug": "google/gemini-2.5-pro",
                    "supports_reasoning": 1,
                    "output_modalities": ["text"],
                    "endpoints": [{"suitable_api": "gemini"}]
                },
                {
                    "slug": "openai/gpt-4o-mini",
                    "supports_reasoning": 0,
                    "output_modalities": ["text"],
                    "endpoints": [{"suitable_api": "chat.completions"}]
                },
                {
                    "slug": "deepseek/deepseek-v4-flash",
                    "supports_reasoning": null,
                    "output_modalities": ["text"],
                    "endpoints": [{"suitable_api": "chat.completions,messages,responses"}]
                }
            ]
        });

        let out = catalog_models(&models_body, Some(&details_body), &BUILDER, None);
        let by_id = |target: &str| {
            out.iter()
                .find(|m| m["id"] == target)
                .unwrap_or_else(|| panic!("missing {target}"))
        };

        // Models without explicit upstream efforts report accurate `capabilities.reasoning` and
        // omit hardcoded `reasoning_efforts` so the host `models.dev` catalog resolves them.
        assert_eq!(
            by_id("anthropic/claude-sonnet-4")["capabilities"]["reasoning"],
            json!(true)
        );
        assert!(
            by_id("anthropic/claude-sonnet-4")
                .get("reasoning_efforts")
                .is_none()
        );
        assert_eq!(
            by_id("openai/gpt-5")["capabilities"]["reasoning"],
            json!(true)
        );
        assert!(by_id("openai/gpt-5").get("reasoning_efforts").is_none());
        assert_eq!(
            by_id("openai/gpt-5")["protocols"],
            json!(["openai_responses"])
        );
        assert_eq!(
            by_id("openai/gpt-5")["preferred_protocol"],
            json!("openai_responses")
        );
        // Live ZenMux anomalies (`supports_reasoning: 0` on gpt-5.1-codex, `null` on deepseek-v4-flash)
        // must still be flagged as reasoning-capable.
        assert_eq!(
            by_id("openai/gpt-5.1-codex")["capabilities"]["reasoning"],
            json!(true)
        );
        assert_eq!(
            by_id("deepseek/deepseek-v4-flash")["capabilities"]["reasoning"],
            json!(true)
        );
        assert_eq!(
            by_id("google/gemini-2.5-pro")["capabilities"]["reasoning"],
            json!(true)
        );
        assert!(
            by_id("google/gemini-2.5-pro")
                .get("reasoning_efforts")
                .is_none()
        );
        assert_eq!(
            by_id("openai/gpt-4o-mini")["capabilities"]["reasoning"],
            json!(false)
        );
        assert_eq!(by_id("openai/gpt-4o-mini")["protocols"], json!(["openai"]));
        assert!(
            by_id("openai/gpt-4o-mini")
                .get("reasoning_efforts")
                .is_none()
        );
        // Explicit upstream `reasoning_efforts` are still preserved verbatim.
        assert_eq!(
            by_id("deepseek/deepseek-r1")["reasoning_efforts"],
            json!(["low", "high"])
        );
        assert_eq!(
            by_id("deepseek/deepseek-r1")["default_reasoning_effort"],
            json!("high")
        );
    }

    #[test]
    fn zenmux_web_search_uses_adapters_builtin_tools_not_pricing() {
        let models_body = json!({
            "data": [
                {"id": "anthropic/claude-sonnet-4-6", "output_modalities": ["text"]},
                {"id": "minimax/minimax-m4", "output_modalities": ["text"]},
                {"id": "google/gemini-2.5-pro", "output_modalities": ["text"]}
            ]
        });
        let details_body = json!({
            "data": [
                {
                    "slug": "anthropic/claude-sonnet-4-6",
                    "output_modalities": ["text"],
                    "pricing_web_search": "0.01",
                    "endpoints": [{
                        "suitable_api": "messages,responses",
                        "adapters": [
                            {"api": "messages", "builtin_tools": ["web_search"]},
                            {"api": "responses", "builtin_tools": ["responses:web_search"]}
                        ]
                    }]
                },
                {
                    "slug": "minimax/minimax-m4",
                    "output_modalities": ["text"],
                    // Non-zero pricing_web_search with empty builtin_tools MUST NOT mark native search!
                    "pricing_web_search": "0.01",
                    "endpoints": [{
                        "suitable_api": "messages,chat.completions",
                        "adapters": [
                            {"api": "messages", "builtin_tools": []},
                            {"api": "chat.completions", "builtin_tools": []}
                        ]
                    }]
                },
                {
                    "slug": "google/gemini-2.5-pro",
                    "output_modalities": ["text"],
                    "endpoints": [{
                        "suitable_api": "gemini",
                        "adapters": [
                            {"api": "gemini", "builtin_tools": ["gemini:web_search"]}
                        ]
                    }]
                }
            ]
        });
        let list = catalog_models(&models_body, Some(&details_body), &PAYG, None);
        let by_id = |id: &str| list.iter().find(|m| m["id"] == id).unwrap();
        assert_eq!(
            by_id("anthropic/claude-sonnet-4-6")["web_search"],
            json!({
                "protocols": ["anthropic", "openai_responses"],
                "with_function_tools": true,
                "quirks": []
            })
        );
        assert_eq!(
            by_id("minimax/minimax-m4")["web_search"],
            json!({
                "protocols": [],
                "with_function_tools": false,
                "quirks": []
            })
        );
        assert_eq!(
            by_id("google/gemini-2.5-pro")["web_search"],
            json!({
                "protocols": ["gemini"],
                "with_function_tools": false,
                "quirks": []
            })
        );
    }
}
