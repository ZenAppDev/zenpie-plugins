use serde_json::Value;
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::{
    catalog::parse_openai_compatible_models,
    check_non_blank_key, format_money, parse_json_f64,
    provider::{DEFAULT_ANTHROPIC_VERSION, SimpleProviderSpec, auth_headers_for_path},
};

pub use zenpie_plugins_kit::STRIPPED_HEADERS;

pub const PROVIDER_ID: &str = "deepseek";
pub const API_HOST: &str = "api.deepseek.com";
pub const API_BASE: &str = "https://api.deepseek.com";
pub const CHAT_URL: &str = "https://api.deepseek.com/v1/chat/completions";
pub const RESPONSES_URL: &str = "https://api.deepseek.com/v1/responses";
pub const MESSAGES_URL: &str = "https://api.deepseek.com/anthropic/v1/messages";
pub const MODELS_URL: &str = "https://api.deepseek.com/models";
pub const BALANCE_URL: &str = "https://api.deepseek.com/user/balance";
pub const CONSOLE_URL: &str = "https://platform.deepseek.com/api_keys";
pub const ANTHROPIC_VERSION: &str = DEFAULT_ANTHROPIC_VERSION;
pub const PROTOCOLS: [&str; 3] = ["openai", "openai_responses", "anthropic"];

pub const SPEC: SimpleProviderSpec = SimpleProviderSpec {
    id: PROVIDER_ID,
    plugin_id: "provider-deepseek",
    display_name: "DeepSeek",
    brand_label: "DeepSeek",
    short_label: "DeepSeek",
    api_host: API_HOST,
    api_base: API_BASE,
    models_url: MODELS_URL,
    console_url: CONSOLE_URL,
    key_label: "DeepSeek API 密钥",
    key_description: "可在 platform.deepseek.com 创建 API 密钥。",
    key_placeholder: "sk-...",
    allowlist_group: "可选设置",
    allowlist_description: "可选：仅展示列表中的模型（留空则展示全部可用模型）。",
    test_description: "使用已保存的 API 密钥请求 DeepSeek 模型列表。",
    models_error_prefix: "获取 DeepSeek 模型列表失败",
    status_summary: "DeepSeek 已就绪 · 支持 OpenAI、Responses 与 Anthropic 格式",
    status_formats: Some("OpenAI · Responses · Anthropic"),
    aggregator: false,
    region: None,
    quota_supported: true,
    aliases: &["deep-seek"],
    key_prefixes: &["sk-"],
    protocols: &PROTOCOLS,
    table_title: "DeepSeek 接口与上游地址",
    table_columns: ["网关路径", "格式", "DeepSeek 地址"],
    table_rows: &[
        ["/v1/chat/completions", "openai", CHAT_URL],
        ["/v1/responses", "openai_responses", RESPONSES_URL],
        ["/v1/messages", "anthropic", MESSAGES_URL],
    ],
    console_link_label: None,
    show_allowlist_in_summary: false,
};

pub fn upstream_url(gateway_path: &str) -> Option<&'static str> {
    zenpie_plugins_kit::provider::match_upstream_url(
        gateway_path,
        &[
            ("/v1/chat/completions", CHAT_URL),
            ("/v1/responses", RESPONSES_URL),
            ("/v1/messages", MESSAGES_URL),
        ],
    )
}

pub fn auth_headers(client_headers: &Value, api_key: &str, gateway_path: &str) -> Vec<Value> {
    auth_headers_for_path(client_headers, api_key, gateway_path, ANTHROPIC_VERSION)
}

pub fn check_key(secret: &str) -> Result<String, PluginError> {
    check_non_blank_key(secret, "DeepSeek")
}

pub fn parse_models(body: &Value, allowlist: Option<&[String]>) -> Result<Vec<Value>, PluginError> {
    parse_openai_compatible_models(body, &PROTOCOLS, API_HOST, false, allowlist)
}

pub fn parse_balance_quota(body: &Value) -> Result<Value, PluginError> {
    use zenpie_plugins_kit::quota::QuotaReply;

    let available = body
        .get("is_available")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut entries: Vec<(&str, f64, Option<f64>, Option<f64>)> = body
        .get("balance_infos")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|i| {
                    let currency = i
                        .get("currency")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("USD");
                    let total = parse_json_f64(i.get("total_balance")).unwrap_or(0.0);
                    let topped_up = parse_json_f64(i.get("topped_up_balance"));
                    let granted = parse_json_f64(i.get("granted_balance"));
                    (currency, total, topped_up, granted)
                })
                .collect()
        })
        .unwrap_or_default();
    entries.sort_by_key(|a| std::cmp::Reverse(a.1 > 0.0));

    let (currency, total, top_up, bonus) =
        entries.first().copied().unwrap_or(("USD", 0.0, None, None));
    let warning = (!available)
        .then(|| "DeepSeek 账户当前不可用，请前往 platform.deepseek.com 检查余额".to_string());
    Ok(QuotaReply::ok(PROVIDER_ID, "DeepSeek")
        .healthy(Some(available))
        .currency(Some(currency.to_string()))
        .balance(Some(total))
        .top_up(top_up)
        .bonus(bonus)
        .display(Some(format_money(total, currency)))
        .warning(warning)
        .into_value())
}

pub fn describe() -> Value {
    SPEC.describe(None)
}

zenpie_plugins_kit::export_provider_plugin!(
    list_providers: list_providers,
    models: wasm::models,
    call: wasm::call,
    quota: wasm::quota,
    ui_describe: wasm::ui_describe,
    ui_invoke_action: wasm::ui_invoke_action,
    api_key_only_msg: "DeepSeek 仅支持通过 API 密钥接入，请在设置页中配置密钥",
);

fn list_providers(_: Value) -> Option<Value> {
    result(Ok(SPEC.providers_payload()))
}

#[cfg(target_arch = "wasm32")]
mod wasm {
    use super::*;
    use serde_json::json;
    use zenpie_plugins_kit::{
        quota::QuotaReply,
        wasm::{
            KeyedJsonReq, acquire_valid_key, bearer_json_headers, fetch_json_with_keypool,
            is_unconfigured_error, pool_of as kit_pool_of,
            simple_provider::{
                SIMPLE_METADATA_TIMEOUT_MS, simple_models, simple_post_call, simple_test_connection,
            },
        },
    };

    pub fn ui_describe(_: Value) -> Option<Value> {
        result(Ok(describe()))
    }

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
                        .label("DeepSeek")
                        .quota_pool(Some(pool))
                        .into_value());
                }
                Err(e) => return Err(e),
            };
            let v = fetch_json_with_keypool(KeyedJsonReq {
                method: "GET",
                url: BALANCE_URL,
                headers: bearer_json_headers(&key),
                body: None,
                timeout_ms: SIMPLE_METADATA_TIMEOUT_MS,
                pool: &pool,
                key_id: &key_id,
                error_prefix: "查询 DeepSeek 余额失败",
            })?;
            parse_balance_quota(&v)
        })())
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
    use serde_json::json;
    use zenpie_decl::{
        PluginUiDescribe, validate_actions, validate_config_schema, validate_status_view,
    };

    #[test]
    fn routing_models_quota_and_ui_decl_validate() {
        assert_eq!(upstream_url("/v1/chat/completions"), Some(CHAT_URL));
        assert_eq!(upstream_url("/v1/responses"), Some(RESPONSES_URL));
        assert_eq!(upstream_url("/v1/messages"), Some(MESSAGES_URL));
        assert_eq!(upstream_url("/v1/messages/count_tokens"), None);
        assert_eq!(upstream_url("/v1/unknown"), None);

        let models = parse_models(
            &json!({"data": [{"id": "deepseek-chat"}, {"id": "deepseek-reasoner"}]}),
            None,
        )
        .expect("models");
        assert_eq!(models.len(), 2);
        assert_eq!(
            models[0]["protocols"],
            json!(["openai", "openai_responses", "anthropic"])
        );
        assert_eq!(
            models[0]["web_search"],
            json!({
                "protocols": ["anthropic", "openai_responses"],
                "with_function_tools": true,
                "quirks": ["deepseek_native_web_tools"],
            })
        );
        assert_eq!(models[1]["capabilities"]["reasoning"], true);

        let q = parse_balance_quota(&json!({
            "is_available": true,
            "balance_infos": [
                {"currency": "USD", "total_balance": "0.00", "granted_balance": "0.00", "topped_up_balance": "0.00"},
                {"currency": "CNY", "total_balance": "42.50", "granted_balance": "2.50", "topped_up_balance": "40.00"}
            ]
        }))
        .expect("quota");
        assert_eq!(q["currency"], "CNY");
        assert_eq!(q["balance"], 42.5);
        assert_eq!(q["top_up"], 40.0);
        assert_eq!(q["bonus"], 2.5);
        assert_eq!(q["display"], "¥42.50");
        assert_eq!(q["healthy"], true);

        let ui: PluginUiDescribe = serde_json::from_value(describe()).expect("decl");
        validate_config_schema(ui.config_schema.as_ref().expect("schema")).expect("schema");
        validate_actions(&ui.actions).expect("actions");
        validate_status_view(ui.status.as_ref().expect("status")).expect("status");
    }
}
