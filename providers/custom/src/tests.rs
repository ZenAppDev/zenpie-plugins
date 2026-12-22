use serde_json::{Value, json};
use zenpie_plugins_kit::{header, header_value};

use super::*;

#[test]
fn empty_settings_creates_zero_instances_and_no_oag_builtins() {
    assert!(instances(&json!({})).is_empty());
    assert!(instances(&json!({"instances": {}})).is_empty());
    assert!(instances(&json!({"api_base": "   "})).is_empty());
    assert!(instances(&json!({"api_base": "ftp://invalid.example.com"})).is_empty());
    assert!(instance(&json!({}), "openai").is_err());
    assert!(instance(&json!({}), "anthropic").is_err());
    assert!(instance(&json!({}), "gemini").is_err());
}

#[test]
fn protocol_and_provider_id_normalization_covers_all_aliases() {
    for alias in [
        "openai",
        "OPENAI_CHAT",
        "openai-chat",
        "chat",
        "chat.completions",
    ] {
        assert_eq!(normalize_protocol(alias), Some("openai"));
    }
    for alias in ["openai_responses", "openai-responses", "responses"] {
        assert_eq!(normalize_protocol(alias), Some("openai_responses"));
    }
    for alias in [
        "anthropic",
        "claude",
        "messages",
        "anthropic_messages",
        "anthropic-messages",
    ] {
        assert_eq!(normalize_protocol(alias), Some("anthropic"));
    }
    for alias in ["gemini", "google", "google_gemini", "google-gemini"] {
        assert_eq!(normalize_protocol(alias), Some("gemini"));
    }
    assert_eq!(normalize_protocol("unknown"), None);

    assert_eq!(
        normalize_provider_id("  My-Relay_01 "),
        Some("my-relay_01".to_string())
    );
    assert_eq!(normalize_provider_id(""), None);
    assert_eq!(normalize_provider_id("-bad"), None);
    assert_eq!(normalize_provider_id("bad/slug"), None);
}

#[test]
fn dual_mode_config_parsing_and_deduplication() {
    // 1. 顶层快捷表单直配（4 协议逐一验证）
    let quick_resp = instances(&json!({
        "api_base": "https://relay.example.com/v1/",
        "protocol": "responses",
        "label": "极速中转",
        "auth_mode": "bearer",
        "models": ["gpt-5.2", "  o3-mini  "]
    }));
    assert_eq!(quick_resp.len(), 1);
    let q = &quick_resp[0];
    assert_eq!(q.id, "custom");
    assert_eq!(q.label, "极速中转");
    assert_eq!(q.kind, "openai_responses");
    assert_eq!(q.protocols, vec!["openai_responses"]);
    assert_eq!(q.base_url, "https://relay.example.com/v1");
    assert_eq!(q.auth_mode, AuthMode::Bearer);
    assert_eq!(
        q.models.as_deref(),
        Some(&["gpt-5.2".to_string(), "o3-mini".to_string()][..])
    );

    // 2. 顶层自定义 provider_id + 多协议组合 + base_url 别名
    let multi_proto = instances(&json!({
        "provider_id": "My_Proxy",
        "base_url": "http://192.168.1.50:4000/v1",
        "protocols": ["chat", "responses", "claude", "chat"],
        "auth_mode": "none"
    }));
    assert_eq!(multi_proto.len(), 1);
    assert_eq!(multi_proto[0].id, "my_proxy");
    assert_eq!(multi_proto[0].label, "自定义接口");
    assert_eq!(multi_proto[0].kind, "openai");
    assert_eq!(
        multi_proto[0].protocols,
        vec!["openai", "openai_responses", "anthropic"]
    );
    assert_eq!(multi_proto[0].auth_mode, AuthMode::None);

    // 3. 多实例 Map + 字段别名 + 与顶层同名时以 instances 为准
    let combined = instances(&json!({
        "api_base": "https://ignored-because-collides.example.com/v1",
        "provider_id": "relay-a",
        "instances": {
            "relay-a": {
                "api_base": "https://a.example.com/v1",
                "protocol": "claude",
                "label": "Relay A",
                "auth_mode": "x-api-key"
            },
            "gm-compat": {
                "base_url": "https://gm.example.com/v1beta/openai/",
                "kind": "google"
            },
            "gm-native": {
                "base_url": "https://gm-native.example.com",
                "kind": "gemini"
            },
            "broken": {
                "base_url": "not-a-url",
                "kind": "openai"
            }
        }
    }));
    assert_eq!(combined.len(), 3);
    let gm_compat = combined.iter().find(|i| i.id == "gm-compat").unwrap();
    assert_eq!(gm_compat.kind, "gemini");
    assert_eq!(gm_compat.protocols, vec!["gemini", "openai"]);

    let gm_native = combined.iter().find(|i| i.id == "gm-native").unwrap();
    assert_eq!(gm_native.protocols, vec!["gemini"]);

    let relay_a = combined.iter().find(|i| i.id == "relay-a").unwrap();
    assert_eq!(relay_a.base_url, "https://a.example.com/v1");
    assert_eq!(relay_a.kind, "anthropic");
    assert_eq!(relay_a.label, "Relay A");
    assert_eq!(relay_a.auth_mode, AuthMode::XApiKey);
}

#[test]
fn smart_upstream_url_deduplicates_v1_and_handles_gemini_paths() {
    let relay_v1 = instance(
        &json!({"api_base": "https://relay.example.com/v1", "protocol": "openai"}),
        "custom",
    )
    .expect("relay_v1");
    assert_eq!(
        relay_v1.upstream_url("/v1/chat/completions").as_deref(),
        Some("https://relay.example.com/v1/chat/completions")
    );
    assert_eq!(
        relay_v1.upstream_url("/v1/responses").as_deref(),
        Some("https://relay.example.com/v1/responses")
    );
    assert_eq!(
        relay_v1.upstream_url("/v1/messages").as_deref(),
        Some("https://relay.example.com/v1/messages")
    );
    assert_eq!(
        relay_v1.upstream_url("/v1/models").as_deref(),
        Some("https://relay.example.com/v1/models")
    );
    assert_eq!(
        relay_v1
            .upstream_url("/v1beta/models/gemini-2.5-pro:generateContent")
            .as_deref(),
        Some("https://relay.example.com/v1beta/models/gemini-2.5-pro:generateContent")
    );
    assert_eq!(relay_v1.upstream_url("/v1/../../admin"), None);

    let relay_root = instance(
        &json!({"api_base": "https://relay.example.com", "protocol": "openai"}),
        "custom",
    )
    .expect("relay_root");
    assert_eq!(
        relay_root.upstream_url("/v1/chat/completions").as_deref(),
        Some("https://relay.example.com/v1/chat/completions")
    );

    let relay_v10 = instance(
        &json!({"api_base": "https://relay.example.com/v10", "protocol": "openai"}),
        "custom",
    )
    .expect("relay_v10");
    assert_eq!(
        relay_v10.upstream_url("/v1/chat/completions").as_deref(),
        Some("https://relay.example.com/v10/v1/chat/completions")
    );

    let gm_compat = instance(
        &json!({"api_base": "https://proxy.example.com/gm/v1beta/openai", "protocol": "gemini"}),
        "custom",
    )
    .expect("gm_compat");
    assert_eq!(gm_compat.models_request_path(), "/v1/models");
    assert_eq!(
        gm_compat.upstream_url("/v1/chat/completions").as_deref(),
        Some("https://proxy.example.com/gm/v1beta/openai/chat/completions")
    );
    assert_eq!(
        gm_compat.upstream_url("/v1/models").as_deref(),
        Some("https://proxy.example.com/gm/v1beta/openai/models")
    );
    assert_eq!(
        gm_compat
            .upstream_url("/v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse")
            .as_deref(),
        Some(
            "https://proxy.example.com/gm/v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse"
        )
    );

    let gm_native = instance(
        &json!({"api_base": "https://proxy.example.com/gm/v1beta", "protocol": "gemini"}),
        "custom",
    )
    .expect("gm_native");
    assert_eq!(gm_native.models_request_path(), "/v1beta/models");
    assert_eq!(
        gm_native.upstream_url("/v1beta/models").as_deref(),
        Some("https://proxy.example.com/gm/v1beta/models")
    );
}

#[test]
fn auth_headers_cover_all_auth_modes_and_keyless_lan() {
    let client = json!([
        header("Authorization", "Bearer zpk_gateway_must_strip"),
        header("x-api-key", "gateway-ant-must-strip"),
        header("x-goog-api-key", "gateway-goog-must-strip"),
        header("User-Agent", "codex-cli/1.0"),
        header("content-type", "application/json")
    ]);

    // Auto mode across protocols & paths
    let multi = instance(
        &json!({
            "api_base": "https://relay.example.com/v1",
            "protocols": ["openai", "openai_responses", "anthropic", "gemini"]
        }),
        "custom",
    )
    .expect("multi");

    let oa =
        Value::Array(multi.auth_headers_for_path(&client, Some("sk-up"), "/v1/chat/completions"));
    assert_eq!(
        header_value(&oa, "authorization").as_deref(),
        Some("Bearer sk-up")
    );
    assert!(header_value(&oa, "x-api-key").is_none());
    assert!(header_value(&oa, "x-goog-api-key").is_none());
    assert_eq!(
        header_value(&oa, "user-agent").as_deref(),
        Some("codex-cli/1.0")
    );

    let ant = Value::Array(multi.auth_headers_for_path(&client, Some("sk-ant"), "/v1/messages"));
    assert_eq!(header_value(&ant, "x-api-key").as_deref(), Some("sk-ant"));
    assert_eq!(
        header_value(&ant, "anthropic-version").as_deref(),
        Some("2023-06-01")
    );
    assert!(header_value(&ant, "authorization").is_none());

    let gm = Value::Array(multi.auth_headers_for_path(
        &client,
        Some("AIza-1"),
        "/v1beta/models/gemini-2.5-pro:generateContent",
    ));
    assert_eq!(
        header_value(&gm, "x-goog-api-key").as_deref(),
        Some("AIza-1")
    );
    assert!(header_value(&gm, "authorization").is_none());

    // Keyless LAN mode: strips client auth headers, still adds anthropic-version on Anthropic path
    let lan_oa = Value::Array(multi.auth_headers_for_path(&client, None, "/v1/chat/completions"));
    assert!(header_value(&lan_oa, "authorization").is_none());
    assert!(header_value(&lan_oa, "x-api-key").is_none());
    assert_eq!(
        header_value(&lan_oa, "user-agent").as_deref(),
        Some("codex-cli/1.0")
    );

    let lan_ant = Value::Array(multi.auth_headers_for_path(&client, None, "/v1/messages"));
    assert!(header_value(&lan_ant, "x-api-key").is_none());
    assert_eq!(
        header_value(&lan_ant, "anthropic-version").as_deref(),
        Some("2023-06-01")
    );

    // Explicit auth_mode overrides
    let forced_bearer = instance(
        &json!({"api_base": "https://relay.example.com", "protocol": "anthropic", "auth_mode": "bearer"}),
        "custom",
    )
    .expect("forced_bearer");
    let fb = Value::Array(forced_bearer.auth_headers_for_path(
        &client,
        Some("sk-bearer"),
        "/v1/messages",
    ));
    assert_eq!(
        header_value(&fb, "authorization").as_deref(),
        Some("Bearer sk-bearer")
    );
    assert_eq!(
        header_value(&fb, "anthropic-version").as_deref(),
        Some("2023-06-01")
    );
    assert!(header_value(&fb, "x-api-key").is_none());

    let forced_x_api = instance(
        &json!({"api_base": "https://relay.example.com", "protocol": "openai", "auth_mode": "x-api-key"}),
        "custom",
    )
    .expect("forced_x_api");
    let fx = Value::Array(forced_x_api.auth_headers_for_path(
        &client,
        Some("sk-x"),
        "/v1/chat/completions",
    ));
    assert_eq!(header_value(&fx, "x-api-key").as_deref(), Some("sk-x"));
    assert!(header_value(&fx, "authorization").is_none());

    let forced_goog = instance(
        &json!({"api_base": "https://relay.example.com", "protocol": "openai", "auth_mode": "x-goog-api-key"}),
        "custom",
    )
    .expect("forced_goog");
    let fg = Value::Array(forced_goog.auth_headers_for_path(
        &client,
        Some("AIza-x"),
        "/v1/chat/completions",
    ));
    assert_eq!(
        header_value(&fg, "x-goog-api-key").as_deref(),
        Some("AIza-x")
    );
    assert!(header_value(&fg, "authorization").is_none());

    let forced_none = instance(
        &json!({"api_base": "http://192.168.1.50:8000/v1", "protocol": "openai", "auth_mode": "none"}),
        "custom",
    )
    .expect("forced_none");
    let fn_hdrs = Value::Array(forced_none.auth_headers_for_path(
        &client,
        Some("sk-ignored"),
        "/v1/chat/completions",
    ));
    assert!(header_value(&fn_hdrs, "authorization").is_none());
    assert!(header_value(&fn_hdrs, "x-api-key").is_none());
    assert!(header_value(&fn_hdrs, "x-goog-api-key").is_none());
}

#[test]
fn model_catalog_parsing_auto_detects_openai_and_gemini_with_allowlist() {
    let oa = instance(
        &json!({
            "api_base": "https://openrouter.ai/api/v1",
            "protocol": "openai_responses",
            "models": ["gpt-5.2", "text-embedding-3-large"]
        }),
        "custom",
    )
    .expect("oa");
    let parsed_oa = oa
        .parse_models_response(&json!({
            "data": [
                {"id": "gpt-5.2"},
                {"id": "gpt-4o-mini"},
                {"id": "text-embedding-3-large"},
                {"id": "whisper-1"}
            ]
        }))
        .expect("parse openai models");
    assert_eq!(parsed_oa.len(), 2);
    assert_eq!(parsed_oa[0]["id"], "gpt-5.2");
    assert_eq!(parsed_oa[0]["protocols"], json!(["openai_responses"]));
    assert_eq!(
        parsed_oa[0]["web_search"]["quirks"],
        json!(["openrouter_web_plugin"])
    );
    assert_eq!(parsed_oa[1]["id"], "text-embedding-3-large");
    assert_eq!(parsed_oa[1]["protocols"], json!(["embeddings"]));

    let gm = instance(
        &json!({
            "api_base": "https://generativelanguage.googleapis.com",
            "protocol": "gemini"
        }),
        "custom",
    )
    .expect("gm");
    let parsed_gm = gm
        .parse_models_response(&json!({
            "models": [
                {
                    "name": "models/gemini-2.5-pro",
                    "displayName": "Gemini 2.5 Pro",
                    "inputTokenLimit": 1048576,
                    "outputTokenLimit": 65536,
                    "supportedGenerationMethods": ["generateContent"]
                },
                {
                    "name": "models/imagen-3.0-generate-002",
                    "supportedGenerationMethods": ["predict"]
                }
            ]
        }))
        .expect("parse gemini models");
    assert_eq!(parsed_gm.len(), 2);
    assert_eq!(parsed_gm[0]["id"], "gemini-2.5-pro");
    assert_eq!(parsed_gm[0]["protocols"], json!(["gemini"]));
    assert_eq!(parsed_gm[0]["limit"]["context"], 1048576);
    assert_eq!(parsed_gm[1]["id"], "imagen-3.0-generate-002");
    assert_eq!(parsed_gm[1]["protocols"], json!(["images"]));
}

#[test]
fn list_presets_has_empty_builtins_four_protocols_and_valid_decl() {
    let payload = list_presets_payload();
    assert_eq!(payload["ok"], true);
    assert_eq!(payload["builtins"], json!([]));
    let templates = payload["templates"].as_array().expect("templates array");
    assert_eq!(templates.len(), 9);
    for id in [
        "lmstudio",
        "llamacpp",
        "gpustack",
        "mlx-serve",
        "omlx",
        "vllm-lan",
        "ollama-lan",
        "new-api",
        "litellm",
    ] {
        assert!(
            templates.iter().any(|t| t["id"] == id),
            "missing preset template `{id}`"
        );
    }
    assert!(templates.iter().all(|t| t["builtin"] == false));
    assert_eq!(payload["presets"], payload["templates"]);
    assert_eq!(
        payload["protocols"],
        json!([
            {"id": "openai", "label": "OpenAI Chat"},
            {"id": "openai_responses", "label": "OpenAI Responses"},
            {"id": "anthropic", "label": "Anthropic Messages"},
            {"id": "gemini", "label": "Google Gemini"}
        ])
    );

    for id in ["new-api", "litellm"] {
        let tmpl = templates
            .iter()
            .find(|t| t["id"] == id)
            .unwrap_or_else(|| panic!("missing `{id}`"));
        assert_eq!(
            tmpl["protocols"],
            json!(["openai", "openai_responses", "anthropic", "gemini"]),
            "template `{id}` must expose gemini alongside openai/responses/anthropic"
        );
    }

    // 按模板 ID 与默认 kind 保存实例（未显式写 protocols）时自动继承多协议列表（含 gemini）
    let from_templates = instances(&json!({
        "instances": {
            "new-api": {
                "kind": "openai",
                "base_url": "https://relay.example.com/v1"
            },
            "litellm": {
                "kind": "openai_responses",
                "base_url": "http://192.168.1.50:4000/v1"
            }
        }
    }));
    assert_eq!(from_templates.len(), 2);
    for inst in &from_templates {
        assert_eq!(
            inst.protocols,
            vec!["openai", "openai_responses", "anthropic", "gemini"]
        );
    }

    let decl_node: zenpie_decl::DeclNode =
        serde_json::from_value(payload["decl"].clone()).expect("valid decl node");
    zenpie_decl::validate_tree(&decl_node).expect("valid decl tree");
}

#[test]
fn ui_describe_validates_with_zenpie_decl_for_remote_and_loopback() {
    for cfg in [
        json!({}),
        json!({
            "api_base": "https://relay.example.com/v1",
            "protocol": "openai_responses"
        }),
        json!({
            "instances": {
                "local-vllm": {
                    "base_url": "http://127.0.0.1:8000/v1",
                    "kind": "openai"
                }
            }
        }),
    ] {
        let raw = describe(&cfg);
        assert_eq!(raw["layout"], "master_detail");
        assert!(raw["presets"].as_array().is_some_and(|a| !a.is_empty()));
        let ui: zenpie_decl::PluginUiDescribe =
            serde_json::from_value(raw).expect("zenpie-decl 1.1 envelope");
        for node in &ui.nodes {
            zenpie_decl::validate_tree(node).expect("valid node");
        }
        zenpie_decl::validate_config_schema(ui.config_schema.as_ref().expect("schema"))
            .expect("valid schema");
        zenpie_decl::validate_actions(&ui.actions).expect("valid actions");
        zenpie_decl::validate_status_view(ui.status.as_ref().expect("status"))
            .expect("valid status");
    }

    let empty_ui = describe(&json!({}));
    assert_eq!(empty_ui["status"]["tone"], "neutral");
    assert_eq!(empty_ui["nodes"][0]["type"], "section");

    let loopback_ui = describe(&json!({
        "api_base": "http://localhost:8000/v1",
        "protocol": "openai"
    }));
    assert_eq!(loopback_ui["status"]["tone"], "ok");
    assert!(
        loopback_ui["status"]["notices"]
            .as_array()
            .expect("notices")
            .is_empty()
    );
}

#[test]
fn ui_describe_binds_api_key_secret_pool_to_custom_provider_id() {
    let custom_cfg = json!({
        "api_base": "https://relay.example.com/v1",
        "provider_id": "My-Relay",
        "protocol": "openai"
    });
    assert_eq!(quick_provider_id(&custom_cfg), "my-relay");
    assert_eq!(quick_provider_id(&json!({})), "custom");
    assert_eq!(
        quick_provider_id(&json!({"provider_id": "-invalid"})),
        "custom"
    );

    let raw = describe(&custom_cfg);
    let fields = raw["config_schema"]["fields"]
        .as_array()
        .expect("config_schema fields");
    let api_key_field = fields
        .iter()
        .find(|f| f["key"] == "api_key")
        .expect("api_key field");
    assert_eq!(api_key_field["kind"]["type"], "secret");
    assert_eq!(api_key_field["kind"]["pool"], "my-relay");

    let ui: zenpie_decl::PluginUiDescribe =
        serde_json::from_value(raw).expect("zenpie-decl 1.1 envelope");
    zenpie_decl::validate_config_schema(ui.config_schema.as_ref().expect("schema"))
        .expect("valid schema with custom provider_id pool");

    let default_raw = describe(&json!({}));
    let default_api_key = default_raw["config_schema"]["fields"]
        .as_array()
        .expect("default fields")
        .iter()
        .find(|f| f["key"] == "api_key")
        .expect("default api_key field");
    assert_eq!(default_api_key["kind"]["pool"], "custom");
}
