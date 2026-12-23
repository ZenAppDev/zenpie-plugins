use serde_json::{Value, json};
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::{
    EMBEDDINGS_PATH, SYSTEMONE_PATH,
    catalog::{attach_provider_pricing, parse_openai_compatible_models},
    format_unix_secs_rfc3339, is_passthrough_protocol, parse_json_f64,
    provider::{DEFAULT_ANTHROPIC_VERSION, SimpleProviderSpec, auth_headers_for_path},
};

pub use zenpie_plugins_kit::STRIPPED_HEADERS;

pub const PROVIDER_ID: &str = "vercel";
pub const API_HOST: &str = "ai-gateway.vercel.sh";
pub const API_BASE: &str = "https://ai-gateway.vercel.sh/v1";
pub const CHAT_URL: &str = "https://ai-gateway.vercel.sh/v1/chat/completions";
pub const RESPONSES_URL: &str = "https://ai-gateway.vercel.sh/v1/responses";
pub const EMBEDDINGS_URL: &str = "https://ai-gateway.vercel.sh/v1/embeddings";
pub const MESSAGES_URL: &str = "https://ai-gateway.vercel.sh/v1/messages";
pub const DECISIONS_URL: &str = "https://ai-gateway.vercel.sh/v1/decisions";
pub const MODELS_URL: &str = "https://ai-gateway.vercel.sh/v1/models";
pub const CREDITS_URL: &str = "https://ai-gateway.vercel.sh/v1/credits";
pub const CONSOLE_URL: &str = "https://vercel.com/ai-gateway";
pub const ANTHROPIC_VERSION: &str = DEFAULT_ANTHROPIC_VERSION;
pub const PROTOCOLS: [&str; 3] = ["openai", "openai_responses", "anthropic"];

pub const SPEC: SimpleProviderSpec = SimpleProviderSpec {
    id: PROVIDER_ID,
    plugin_id: "provider-vercel",
    display_name: "Vercel AI Gateway",
    brand_label: "Vercel AI Gateway",
    short_label: "Vercel",
    api_host: API_HOST,
    api_base: API_BASE,
    models_url: MODELS_URL,
    console_url: CONSOLE_URL,
    key_label: "Vercel AI Gateway 密钥",
    key_description: "在 Vercel AI Gateway 控制台创建的 vck_... API 密钥。",
    key_placeholder: "vck_...",
    allowlist_group: "模型筛选",
    allowlist_description: "可选：仅展示列表中的模型（如 openai/gpt-5，留空则展示全部可用模型）。",
    test_description: "使用已保存的 API 密钥请求 Vercel AI Gateway 模型列表。",
    models_error_prefix: "获取 Vercel AI Gateway 模型列表失败",
    status_summary: "Vercel AI Gateway 已就绪 · 全部模型",
    status_formats: Some("OpenAI · Responses · Anthropic · Embeddings · Decisions"),
    aggregator: true,
    region: None,
    quota_supported: true,
    aliases: &["vercel-ai-gateway", "vercel-ai"],
    key_prefixes: &["vck_"],
    protocols: &PROTOCOLS,
    table_title: "Vercel AI Gateway 接口与上游地址",
    table_columns: ["网关路径", "协议", "Vercel 上游地址"],
    table_rows: &[
        ["/v1/chat/completions", "openai", CHAT_URL],
        ["/v1/responses", "openai_responses", RESPONSES_URL],
        ["/v1/messages", "anthropic", MESSAGES_URL],
        [EMBEDDINGS_PATH, "embeddings", EMBEDDINGS_URL],
        [SYSTEMONE_PATH, "systemone", DECISIONS_URL],
    ],
    console_link_label: Some("Vercel AI Gateway 控制台"),
    show_allowlist_in_summary: true,
};

pub fn upstream_url(gateway_path: &str) -> Option<&'static str> {
    zenpie_plugins_kit::provider::match_upstream_url(
        gateway_path,
        &[
            ("/v1/chat/completions", CHAT_URL),
            ("/v1/responses", RESPONSES_URL),
            ("/v1/messages", MESSAGES_URL),
            (EMBEDDINGS_PATH, EMBEDDINGS_URL),
            (SYSTEMONE_PATH, DECISIONS_URL),
        ],
    )
}

pub fn auth_headers(client_headers: &Value, api_key: &str, gateway_path: &str) -> Vec<Value> {
    auth_headers_for_path(client_headers, api_key, gateway_path, ANTHROPIC_VERSION)
}

pub fn check_key(secret: &str) -> Result<String, PluginError> {
    zenpie_plugins_kit::check_non_blank_key(secret, "Vercel AI Gateway")
}

pub fn parse_allowlist(settings_val: &Value) -> Option<Vec<String>> {
    zenpie_plugins_kit::provider::parse_simple_allowlist(settings_val)
}

fn parse_per_1m(v: Option<&Value>) -> Option<f64> {
    let per_token = match v? {
        Value::String(s) => s.trim().parse::<f64>().ok()?,
        Value::Number(n) => n.as_f64()?,
        _ => return None,
    };
    if !per_token.is_finite() || per_token < 0.0 {
        return None;
    }
    Some((per_token * 1_000_000.0 * 10_000.0).round() / 10_000.0)
}

fn has_tag(obj: &serde_json::Map<String, Value>, target: &str) -> bool {
    obj.get("tags")
        .and_then(Value::as_array)
        .is_some_and(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .any(|t| t.eq_ignore_ascii_case(target))
        })
}

pub fn parse_models(body: &Value, allowlist: Option<&[String]>) -> Result<Vec<Value>, PluginError> {
    let mut out = parse_openai_compatible_models(body, &PROTOCOLS, API_HOST, false, allowlist)?;
    for item in &mut out {
        let Some(entry) = item.as_object_mut() else {
            continue;
        };
        let is_special = entry
            .get("protocols")
            .and_then(Value::as_array)
            .is_some_and(|arr| {
                !arr.is_empty()
                    && arr
                        .iter()
                        .filter_map(Value::as_str)
                        .all(|p| matches!(p, "images" | "videos") || is_passthrough_protocol(p))
            });
        let pricing_val = entry.remove("pricing");
        if !is_special {
            if has_tag(entry, "vision") {
                let caps = entry
                    .entry("capabilities".to_string())
                    .or_insert_with(|| json!({}));
                if let Some(c) = caps.as_object_mut() {
                    c.insert("supports_images".into(), json!(true));
                }
            }
            if has_tag(entry, "reasoning") {
                let caps = entry
                    .entry("capabilities".to_string())
                    .or_insert_with(|| json!({}));
                if let Some(c) = caps.as_object_mut() {
                    c.entry("reasoning").or_insert_with(|| json!(true));
                }
            }
            let mut limit = serde_json::Map::new();
            if let Some(c) = entry
                .get("context_window")
                .or_else(|| entry.get("context_length"))
                .and_then(Value::as_u64)
                .filter(|&n| n > 0)
            {
                limit.insert("context".into(), json!(c));
            }
            if let Some(max_out) = entry
                .get("max_tokens")
                .or_else(|| entry.get("max_output_tokens"))
                .and_then(Value::as_u64)
                .filter(|&n| n > 0)
            {
                limit.insert("output".into(), json!(max_out));
            }
            if !limit.is_empty() {
                entry.insert("limit".into(), Value::Object(limit));
            }
        }
        if let Some(pricing) = pricing_val
            && let (Some(inp), Some(outp)) = (
                parse_per_1m(pricing.get("input").or_else(|| pricing.get("prompt"))),
                parse_per_1m(pricing.get("output").or_else(|| pricing.get("completion"))),
            )
        {
            attach_provider_pricing(
                entry,
                json!({
                    "input": inp,
                    "output": outp,
                    "currency": "USD",
                }),
            );
        }
    }
    Ok(out)
}

fn parse_timestamp(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::String(s) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        Value::Number(n) => {
            let raw = n.as_i64()?;
            let secs = if raw > 1_000_000_000_000 {
                raw / 1000
            } else {
                raw
            };
            Some(format_unix_secs_rfc3339(secs))
        }
        _ => None,
    }
}

fn format_usd(amount: f64) -> String {
    let abs = amount.abs();
    let prefix = if amount < 0.0 { "-$" } else { "$" };
    if abs > 0.0 && (abs * 100.0).fract().abs() > 1e-6 {
        format!("{prefix}{abs:.4}")
    } else {
        format!("{prefix}{abs:.2}")
    }
}

pub fn parse_credits_quota(body: &Value) -> Result<Value, PluginError> {
    use zenpie_plugins_kit::quota::{QuotaReply, QuotaWindow};

    let data = body.get("data").filter(|d| d.is_object()).unwrap_or(body);
    let balance = parse_json_f64(data.get("balance"));
    let total_used = parse_json_f64(data.get("total_used"));
    let token_pass = data.get("token_pass").and_then(Value::as_object);
    if balance.is_none() && token_pass.is_none() {
        return Err(PluginError::internal(
            "Vercel AI Gateway Credits 响应缺少 balance 字段",
        ));
    }

    let mut windows = Vec::new();
    if let Some(tp) = token_pass {
        let remaining = parse_json_f64(tp.get("remaining"));
        let limit = parse_json_f64(tp.get("limit").or_else(|| tp.get("total")));
        let used = parse_json_f64(tp.get("used")).or_else(|| match (limit, remaining) {
            (Some(l), Some(r)) => Some((l - r).max(0.0)),
            _ => None,
        });
        let usage_percent = match (used, limit) {
            (Some(u), Some(l)) if l > 0.0 => Some(((u / l) * 10_000.0).round() / 100.0),
            _ => None,
        };
        let resets_at = parse_timestamp(tp.get("resets_at"));
        let unit = tp
            .get("unit")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        windows.push(
            QuotaWindow::new("Token Pass")
                .used(used)
                .limit(limit)
                .remaining(remaining)
                .usage_percent(usage_percent)
                .resets_at(resets_at)
                .unit(unit)
                .aside(true),
        );
    }

    let display = balance.map(format_usd);
    let healthy = balance.is_none_or(|b| b >= 0.0);
    let warning = (!healthy)
        .then(|| format!("Vercel AI Gateway 账户余额已透支，请前往控制台充值：{CONSOLE_URL}"));
    Ok(QuotaReply::ok(PROVIDER_ID, "Vercel AI Gateway")
        .currency(Some("USD".into()))
        .balance(balance)
        .used(total_used)
        .display(display)
        .healthy(Some(healthy))
        .warning(warning)
        .windows(windows)
        .into_value())
}

pub fn describe(settings_val: &Value) -> Value {
    SPEC.describe(Some(settings_val))
}

zenpie_plugins_kit::export_provider_plugin!(
    list_providers: list_providers,
    models: wasm::models,
    call: wasm::call,
    quota: wasm::quota,
    ui_describe: wasm::ui_describe,
    ui_invoke_action: wasm::ui_invoke_action,
    api_key_only_msg: "Vercel AI Gateway 仅支持通过 API 密钥接入，请在设置页中配置密钥",
);

fn list_providers(_: Value) -> Option<Value> {
    result(Ok(SPEC.providers_payload()))
}

#[cfg(target_arch = "wasm32")]
mod wasm {
    use super::*;
    use zenpie_plugins_kit::{
        quota::QuotaReply,
        wasm::{
            KeyedJsonReq, acquire_valid_key, bearer_json_headers, fetch_json_with_keypool,
            is_unconfigured_error, pool_of as kit_pool_of, settings,
            simple_provider::{
                SIMPLE_METADATA_TIMEOUT_MS, simple_models, simple_post_call, simple_test_connection,
            },
        },
    };

    pub fn models(args: Value) -> Option<Value> {
        simple_models(&SPEC, &args, parse_models)
    }

    pub fn call(args: Value) -> Option<Value> {
        simple_post_call(&SPEC, &args, upstream_url, auth_headers)
    }

    pub fn quota(args: Value) -> Option<Value> {
        result((|| {
            let pool = kit_pool_of(&args, PROVIDER_ID);
            let (key_id, key) = match acquire_valid_key(&pool, check_key) {
                Ok(pair) => pair,
                Err(e) if is_unconfigured_error(&e) => {
                    return Ok(QuotaReply::unconfigured(e.message)
                        .plan(PROVIDER_ID)
                        .label("Vercel AI Gateway")
                        .quota_pool(Some(pool))
                        .into_value());
                }
                Err(e) => return Err(e),
            };
            let v = fetch_json_with_keypool(KeyedJsonReq {
                method: "GET",
                url: CREDITS_URL,
                headers: bearer_json_headers(&key),
                body: None,
                timeout_ms: SIMPLE_METADATA_TIMEOUT_MS,
                pool: &pool,
                key_id: &key_id,
                error_prefix: "查询 Vercel AI Gateway Credits 失败",
            })?;
            parse_credits_quota(&v)
        })())
    }

    pub fn ui_describe(_: Value) -> Option<Value> {
        result(Ok(describe(&settings("default"))))
    }

    pub fn ui_invoke_action(args: Value) -> Option<Value> {
        simple_test_connection(&SPEC, &args, |pid| {
            models(json!({ "provider-id": pid, "cred": {} }))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zenpie_decl::{
        PluginUiDescribe, validate_actions, validate_config_schema, validate_status_view,
    };

    #[test]
    fn routing_models_credits_and_ui_decl_validate() {
        assert_eq!(upstream_url("/v1/chat/completions"), Some(CHAT_URL));
        assert_eq!(upstream_url("/v1/responses"), Some(RESPONSES_URL));
        assert_eq!(upstream_url("/v1/messages"), Some(MESSAGES_URL));
        assert_eq!(upstream_url(EMBEDDINGS_PATH), Some(EMBEDDINGS_URL));
        assert_eq!(upstream_url(SYSTEMONE_PATH), Some(DECISIONS_URL));
        assert_eq!(upstream_url("/v1/rerank"), None);

        let catalog = parse_models(
            &json!({
                "data": [
                    {
                        "id": "anthropic/claude-sonnet-4",
                        "context_window": 200_000,
                        "max_tokens": 16_384,
                        "tags": ["vision", "reasoning"],
                        "pricing": { "input": "0.000003", "output": "0.000015" }
                    },
                    {
                        "id": "openai/text-embedding-3-small",
                        "supported_apis": ["embeddings"]
                    }
                ]
            }),
            None,
        )
        .expect("models");
        assert_eq!(catalog.len(), 2);
        assert_eq!(catalog[0]["capabilities"]["supports_images"], true);
        assert_eq!(catalog[0]["capabilities"]["pricing"]["input"], 3.0);
        assert_eq!(catalog[0]["capabilities"]["pricing"]["source"], "provider");
        assert_eq!(catalog[1]["protocols"], json!(["embeddings"]));

        let q = parse_credits_quota(&json!({
            "balance": "14.50",
            "total_used": "5.50",
            "token_pass": {
                "remaining": 4.25,
                "limit": 10.0,
                "resets_at": "2026-12-31T00:00:00Z"
            }
        }))
        .expect("credits");
        assert_eq!(q["currency"], "USD");
        assert_eq!(q["balance"], 14.5);
        assert_eq!(q["display"], "$14.50");
        assert_eq!(q["windows"][0]["name"], "Token Pass");
        assert_eq!(q["windows"][0]["aside"], true);
        assert_eq!(q["windows"][0]["resets_at"], "2026-12-31T00:00:00Z");
        assert_eq!(q["windows"][0]["remaining"], 4.25);

        let ui: PluginUiDescribe = serde_json::from_value(describe(&json!({}))).expect("decl");
        validate_config_schema(ui.config_schema.as_ref().expect("schema")).expect("schema");
        validate_actions(&ui.actions).expect("actions");
        validate_status_view(ui.status.as_ref().expect("status")).expect("status");
    }
}
