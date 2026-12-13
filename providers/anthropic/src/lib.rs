//! `provider-anthropic`：Anthropic 官方 Claude 模型供应商插件（`provider` 多例槽位）。
//!
//! 支持 Anthropic Messages（`/v1/messages`）与 Token 计数（`/v1/messages/count_tokens`）
//! 零拷贝句柄直通、实时模型目录拉取（含 Claude 推理档位推断与原生联网搜索能力声明）。

use serde_json::{Value, json};
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::{
    catalog::parse_openai_compatible_models,
    check_non_blank_key, header,
    provider::{
        COUNT_TOKENS_PATH, DEFAULT_ANTHROPIC_VERSION, MESSAGES_PATH, anthropic_auth_headers,
        is_post_only, parse_simple_allowlist,
    },
};

pub use zenpie_plugins_kit::STRIPPED_HEADERS;

/// Provider ID 与缺省 KeyPool 名。
pub const PROVIDER_ID: &str = "anthropic";
/// Anthropic 官方根地址。
pub const API_BASE: &str = "https://api.anthropic.com";
/// Anthropic 官方主机名。
pub const API_HOST: &str = "api.anthropic.com";
/// Anthropic Messages 上游地址。
pub const MESSAGES_URL: &str = "https://api.anthropic.com/v1/messages";
/// Anthropic Messages Token 计数上游地址。
pub const COUNT_TOKENS_URL: &str = "https://api.anthropic.com/v1/messages/count_tokens";
/// 模型目录地址。
pub const MODELS_URL: &str = "https://api.anthropic.com/v1/models";
/// Anthropic 控制台密钥管理地址。
pub const CONSOLE_KEYS_URL: &str = "https://console.anthropic.com/settings/keys";
/// 默认 `anthropic-version` 请求头。
pub const ANTHROPIC_VERSION: &str = DEFAULT_ANTHROPIC_VERSION;
/// 支持协议列表。
pub const PROTOCOLS: [&str; 1] = ["anthropic"];

/// 网关路径 → Anthropic 上游 URL（严格白名单，防止路径穿越）。
pub fn upstream_url(gateway_path: &str) -> Option<&'static str> {
    if gateway_path.contains('#') {
        return None;
    }
    let path = gateway_path.split('?').next().unwrap_or(gateway_path);
    match path {
        MESSAGES_PATH => Some(MESSAGES_URL),
        COUNT_TOKENS_PATH => Some(COUNT_TOKENS_URL),
        _ => None,
    }
}

/// 组装转发给 Anthropic 的请求头：
/// 剥离 `STRIPPED_HEADERS`，注入 `x-api-key`，缺省补充 `anthropic-version: 2023-06-01`，
/// 原样保留 `anthropic-beta` 与 `User-Agent` 等业务头。
pub fn auth_headers(client_headers: &Value, api_key: &str) -> Vec<Value> {
    anthropic_auth_headers(client_headers, api_key, ANTHROPIC_VERSION)
}

/// 组装请求 Anthropic `/v1/models` 的元数据请求头。
pub fn models_headers(api_key: &str) -> Vec<Value> {
    let mut headers = auth_headers(&Value::Null, api_key);
    headers.push(header("accept", "application/json"));
    headers
}

/// 校验 API Key 非空且不含空白或控制字符。
pub fn check_key(secret: &str) -> Result<String, PluginError> {
    check_non_blank_key(secret, "Anthropic")
}

/// 解析设置中的可选模型白名单。
pub fn parse_allowlist(settings_val: &Value) -> Option<Vec<String>> {
    parse_simple_allowlist(settings_val)
}

/// 解析 Anthropic `/v1/models` 响应并附加推理档位与原生联网搜索能力声明。
pub fn parse_models(body: &Value, allowlist: Option<&[String]>) -> Result<Vec<Value>, PluginError> {
    parse_openai_compatible_models(body, &PROTOCOLS, API_HOST, false, allowlist)
}

/// 判断推理请求方法是否合法（仅允许 `POST`）。
pub fn is_allowed_method(method: &str) -> bool {
    is_post_only(method)
}

/// 声明式设置页（`zenpie-decl 1.1` `config_schema` / `actions` / `status`）。
pub fn describe(settings_val: &Value) -> Value {
    let allowlist_count = parse_allowlist(settings_val).map_or(0, |l| l.len());
    let filter_summary = if allowlist_count == 0 {
        "全部模型".to_string()
    } else {
        format!("白名单 {allowlist_count} 个")
    };
    json!({
        "layout": "form_settings",
        "nodes": [
            {"type": "section", "title": "Anthropic 接口与上游地址", "children": [
                {"type": "table", "columns": ["网关路径", "协议", "Anthropic 上游地址"], "rows": [
                    [MESSAGES_PATH, "anthropic", MESSAGES_URL],
                    [COUNT_TOKENS_PATH, "anthropic", COUNT_TOKENS_URL]
                ]},
                {"type": "form", "children": [
                    {"type": "link", "label": "Anthropic 控制台密钥管理（console.anthropic.com）", "url": CONSOLE_KEYS_URL}
                ]}
            ]}
        ],
        "config_schema": {
            "title": "Anthropic 密钥与选项",
            "description": "配置你的 Anthropic API 密钥（将加密保存在本机密钥库中）。",
            "module": "default",
            "fields": [
                {
                    "key": "api_key",
                    "label": "Anthropic API 密钥",
                    "description": "可在 console.anthropic.com/settings/keys 创建 sk-ant-... API 密钥。",
                    "group": "密钥配置",
                    "kind": { "type": "secret", "pool": PROVIDER_ID },
                    "placeholder": "sk-ant-..."
                },
                {
                    "key": "models",
                    "label": "模型白名单",
                    "description": "可选：仅展示列表中的模型（留空则展示全部可用模型）。",
                    "group": "模型筛选",
                    "kind": { "type": "string_list" },
                    "advanced": true
                }
            ]
        },
        "actions": [
            {
                "id": "test_connection",
                "label": "测试连接",
                "description": "使用已保存的 API 密钥请求 Anthropic 模型列表。",
                "style": "default"
            }
        ],
        "status": {
            "summary": format!("Anthropic 已就绪 · {filter_summary}"),
            "tone": "ok",
            "items": [
                { "label": "上游域名", "value": API_HOST, "tone": "ok", "mono": true },
                { "label": "支持格式", "value": "Anthropic Messages", "tone": "neutral", "mono": false },
                { "label": "密钥标识", "value": "provider-anthropic/anthropic", "tone": "neutral", "mono": true }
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
zenpie_plugin::export!("provider", "quota", quota_unsupported);
zenpie_plugin::export!("ui-decl", "describe", ui_describe);
zenpie_plugin::export!("ui-decl", "render-view", ui_describe);
zenpie_plugin::export!("ui-decl", "invoke-action", ui_invoke_action);

fn api_key_only(_: Value) -> Option<Value> {
    result(Err(PluginError::unsupported(
        "Anthropic 仅支持通过 API 密钥接入，请在设置页中配置密钥",
    )))
}

fn quota_unsupported(_: Value) -> Option<Value> {
    result(Err(PluginError::unsupported(
        "Anthropic 暂不支持通过 API 查询账户配额，请前往 console.anthropic.com 查看用量与账单",
    )))
}

fn list_providers(_: Value) -> Option<Value> {
    result(Ok(json!([{
        "id": PROVIDER_ID,
        "name": "Anthropic",
        "kind": PROVIDER_ID,
        "protocols": PROTOCOLS,
        "auth": ["api_key"],
        "quota_supported": false,
        "default_base_url": API_BASE,
    }])))
}

#[cfg(target_arch = "wasm32")]
mod wasm {
    use super::*;
    use zenpie_plugin::guest::host;
    use zenpie_plugins_kit::{
        key_outcome, retry_after_ms, str_of,
        wasm::{
            acquire_valid_key, drop_req_body, http, pool_of as kit_pool_of, report_send_failure,
            settings,
        },
    };

    const METADATA_TIMEOUT_MS: u32 = 15_000;
    const CALL_TIMEOUT_MS: u64 = 600_000;

    fn pool_of(args: &Value) -> String {
        kit_pool_of(args, PROVIDER_ID)
    }

    fn acquire_valid(pool: &str) -> Result<(String, String), PluginError> {
        acquire_valid_key(pool, check_key)
    }

    pub fn ui_describe(_: Value) -> Option<Value> {
        result(Ok(describe(&settings("default"))))
    }

    pub fn models(args: Value) -> Option<Value> {
        result((|| {
            let allowlist = parse_allowlist(&settings("default"));
            let pool = pool_of(&args);
            let (key_id, key) = acquire_valid(&pool)?;
            let (status, headers, body) = match http(
                "GET",
                MODELS_URL,
                models_headers(&key),
                None,
                METADATA_TIMEOUT_MS,
            ) {
                Ok(r) => r,
                Err(e) => {
                    report_send_failure(&pool, &key_id, &e);
                    return Err(e);
                }
            };
            let (outcome, retry) = key_outcome(status, retry_after_ms(&headers));
            host::keypool_report(&pool, &key_id, outcome, retry);
            if status >= 400 {
                return Err(match outcome {
                    "unauthorized" => PluginError::new(
                        "unauthorized",
                        format!("Anthropic 鉴权失败：HTTP {status}"),
                    ),
                    "quota-exhausted" | "rate-limited" => PluginError::quota_exhausted(
                        format!("Anthropic 限流或配额不足：HTTP {status}"),
                        retry,
                    ),
                    _ => {
                        PluginError::internal(format!("获取 Anthropic 模型列表失败：HTTP {status}"))
                    }
                });
            }
            let parsed: Value = serde_json::from_slice(&body)
                .map_err(|_| PluginError::internal("Anthropic 模型列表不是合法 JSON"))?;
            Ok(Value::Array(parse_models(&parsed, allowlist.as_deref())?))
        })())
    }

    pub fn call(args: Value) -> Option<Value> {
        result((|| {
            let req = &args["req"];
            let method = req.get("method").and_then(Value::as_str).unwrap_or("POST");
            if !is_allowed_method(method) {
                drop_req_body(req);
                return Err(PluginError::invalid_input(format!(
                    "provider-anthropic 推理接口只支持 POST，收到 `{method}`"
                )));
            }
            let gateway_path = str_of(req, "url");
            let Some(url) = upstream_url(gateway_path) else {
                drop_req_body(req);
                return Err(PluginError::invalid_input(format!(
                    "provider-anthropic 不支持推理路径 `{gateway_path}`"
                )));
            };
            let pool = pool_of(&args);
            let (key_id, key) = match acquire_valid(&pool) {
                Ok(pair) => pair,
                Err(e) => {
                    drop_req_body(req);
                    return Err(e);
                }
            };
            let resp = match host::http_send(&json!({
                "method": "POST",
                "url": url,
                "headers": auth_headers(&req["headers"], &key),
                // 零拷贝句柄直通：请求体字节不进入 Wasm 内存
                "body": req.get("body").cloned().unwrap_or(Value::Null),
                "timeout-ms": req
                    .get("timeout-ms")
                    .and_then(Value::as_u64)
                    .unwrap_or(CALL_TIMEOUT_MS),
            })) {
                Ok(r) => r,
                Err(e) => {
                    report_send_failure(&pool, &key_id, &e);
                    return Err(e);
                }
            };
            let status = resp.get("status").and_then(Value::as_u64).unwrap_or(0) as u16;
            let (outcome, retry) = key_outcome(status, retry_after_ms(&resp["headers"]));
            host::keypool_report(&pool, &key_id, outcome, retry);
            Ok(resp)
        })())
    }

    pub fn ui_invoke_action(args: Value) -> Option<Value> {
        let call = args.get("call").unwrap_or(&args);
        let action = str_of(call, "action");
        if action != "test_connection" {
            return result(Err(PluginError::unsupported(format!(
                "provider-anthropic 不支持动作 `{action}`"
            ))));
        }
        let Some(reply) = models(json!({ "provider-id": PROVIDER_ID, "cred": {} })) else {
            return result(Err(PluginError::internal("测试连接未返回结果")));
        };
        match zenpie_plugin::unwrap_result(reply) {
            Ok(list) => {
                let count = list.as_array().map_or(0, Vec::len);
                result(Ok(json!({
                    "ok": true,
                    "provider_id": PROVIDER_ID,
                    "models_count": count,
                    "message": format!("已连接到 Anthropic（获取到 {count} 个可用模型）。"),
                })))
            }
            Err(e) => result(Err(e)),
        }
    }
}

#[cfg(target_arch = "wasm32")]
use wasm::{call, models, ui_describe, ui_invoke_action};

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
#[cfg(not(target_arch = "wasm32"))]
fn ui_invoke_action(_: Value) -> Option<Value> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use zenpie_decl::{
        PluginUiDescribe, validate_actions, validate_config_schema, validate_status_view,
    };
    use zenpie_plugins_kit::header_value;

    #[test]
    fn routing_and_method_whitelist() {
        assert_eq!(upstream_url("/v1/messages"), Some(MESSAGES_URL));
        assert_eq!(upstream_url("/v1/messages?beta=true"), Some(MESSAGES_URL));
        assert_eq!(
            upstream_url("/v1/messages/count_tokens"),
            Some(COUNT_TOKENS_URL)
        );
        assert_eq!(upstream_url("/v1/chat/completions"), None);
        assert_eq!(upstream_url("/v1/responses"), None);
        assert_eq!(upstream_url("/v1/models"), None);
        assert_eq!(upstream_url("/v1/messages/../models"), None);
        assert_eq!(upstream_url("/v1/messages#frag"), None);

        assert!(is_allowed_method("POST"));
        assert!(is_allowed_method("post"));
        assert!(!is_allowed_method("GET"));
        assert!(!is_allowed_method("DELETE"));
    }

    #[test]
    fn auth_headers_and_key_validation() {
        assert_eq!(
            check_key("  sk-ant-api03-test  ").expect("valid key"),
            "sk-ant-api03-test"
        );
        assert!(check_key("").is_err());
        assert!(check_key("   ").is_err());
        assert!(check_key("sk-ant bad").is_err());
        assert!(check_key("sk-ant\r\nbad").is_err());
        assert!(check_key("sk-ant\x00bad").is_err());

        let client = Value::Array(vec![
            header("authorization", "Bearer client-token"),
            header("x-api-key", "sk-client"),
            header("host", "gateway.local"),
            header("cookie", "a=1"),
            header("anthropic-beta", "interleaved-thinking-2025-05-14"),
            header("user-agent", "claude-code/2.0"),
            header("content-type", "application/json"),
        ]);
        let out = Value::Array(auth_headers(&client, "sk-ant-real"));
        assert_eq!(
            header_value(&out, "x-api-key").as_deref(),
            Some("sk-ant-real")
        );
        assert_eq!(
            header_value(&out, "anthropic-version").as_deref(),
            Some("2023-06-01")
        );
        assert_eq!(
            header_value(&out, "anthropic-beta").as_deref(),
            Some("interleaved-thinking-2025-05-14")
        );
        assert_eq!(
            header_value(&out, "user-agent").as_deref(),
            Some("claude-code/2.0")
        );
        assert_eq!(
            header_value(&out, "content-type").as_deref(),
            Some("application/json")
        );
        assert!(header_value(&out, "authorization").is_none());
        assert!(header_value(&out, "host").is_none());
        assert!(header_value(&out, "cookie").is_none());

        // 客户端自带 anthropic-version 时原样保留且不重复注入
        let with_ver = Value::Array(vec![header("anthropic-version", "2024-10-22")]);
        let out_ver = auth_headers(&with_ver, "sk-ant-real");
        let ver_count = out_ver
            .iter()
            .filter(|h| {
                h.get("name")
                    .and_then(Value::as_str)
                    .is_some_and(|n| n.eq_ignore_ascii_case("anthropic-version"))
            })
            .count();
        assert_eq!(ver_count, 1);
        assert_eq!(
            header_value(&Value::Array(out_ver), "anthropic-version").as_deref(),
            Some("2024-10-22")
        );

        let mh = Value::Array(models_headers("sk-ant-real"));
        assert_eq!(
            header_value(&mh, "x-api-key").as_deref(),
            Some("sk-ant-real")
        );
        assert_eq!(
            header_value(&mh, "anthropic-version").as_deref(),
            Some("2023-06-01")
        );
        assert_eq!(
            header_value(&mh, "accept").as_deref(),
            Some("application/json")
        );
    }

    #[test]
    fn models_parsing_reasoning_web_search_and_allowlist() {
        let body = json!({
            "data": [
                {"id": "claude-opus-4-7", "display_name": "Claude Opus 4.7"},
                {"id": "claude-sonnet-4-6", "display_name": "Claude Sonnet 4.6"},
                {"id": "claude-3-5-haiku-20241022", "display_name": "Claude 3.5 Haiku"},
                {"id": "claude-sonnet-4-6", "display_name": "Duplicate"}
            ]
        });
        let all = parse_models(&body, None).expect("parse models");
        assert_eq!(all.len(), 3);

        assert_eq!(all[0]["id"], "claude-opus-4-7");
        assert_eq!(all[0]["name"], "Claude Opus 4.7");
        assert_eq!(all[0]["protocols"], json!(["anthropic"]));
        assert_eq!(all[0]["capabilities"]["reasoning"], true);
        assert_eq!(
            all[0]["reasoning_efforts"],
            json!(["low", "medium", "high", "xhigh", "max"])
        );
        assert_eq!(
            all[0]["web_search"],
            json!({
                "protocols": ["anthropic"],
                "with_function_tools": true,
                "quirks": [],
            })
        );

        assert_eq!(all[1]["id"], "claude-sonnet-4-6");
        assert_eq!(all[1]["capabilities"]["reasoning"], true);
        assert_eq!(
            all[1]["reasoning_efforts"],
            json!(["low", "medium", "high", "max"])
        );

        assert_eq!(all[2]["id"], "claude-3-5-haiku-20241022");
        assert_eq!(all[2]["capabilities"]["reasoning"], false);
        assert!(all[2].get("reasoning_efforts").is_none());

        let allow =
            parse_allowlist(&json!({"models": [" claude-sonnet-4-6 ", ""]})).expect("allowlist");
        let filtered = parse_models(&body, Some(&allow)).expect("filtered");
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0]["id"], "claude-sonnet-4-6");

        assert!(parse_models(&json!({"unexpected": true}), None).is_err());
    }

    #[test]
    fn list_providers_unsupported_and_ui_decl_validate() {
        let listed =
            zenpie_plugin::unwrap_result(list_providers(json!({})).expect("listed")).expect("ok");
        assert_eq!(
            listed,
            json!([{
                "id": "anthropic",
                "name": "Anthropic",
                "kind": "anthropic",
                "protocols": ["anthropic"],
                "auth": ["api_key"],
                "quota_supported": false,
                "default_base_url": "https://api.anthropic.com",
            }])
        );

        let auth_err = zenpie_plugin::unwrap_result(api_key_only(json!({})).expect("err"))
            .expect_err("unsupported");
        assert_eq!(auth_err.code, "unsupported");
        let quota_err = zenpie_plugin::unwrap_result(quota_unsupported(json!({})).expect("err"))
            .expect_err("unsupported");
        assert_eq!(quota_err.code, "unsupported");

        let raw = describe(&json!({}));
        assert_eq!(raw["layout"], "form_settings");
        assert_eq!(
            raw["nodes"][0]["children"][1]["children"][0]["url"],
            CONSOLE_KEYS_URL
        );
        let ui: PluginUiDescribe = serde_json::from_value(raw).expect("decl");
        validate_config_schema(ui.config_schema.as_ref().expect("schema")).expect("schema");
        validate_actions(&ui.actions).expect("actions");
        validate_status_view(ui.status.as_ref().expect("status")).expect("status");

        let with_allow = describe(&json!({"models": ["claude-sonnet-4-6", "claude-opus-4-7"]}));
        assert!(
            with_allow["status"]["summary"]
                .as_str()
                .unwrap_or_default()
                .contains("白名单 2 个")
        );
    }
}
