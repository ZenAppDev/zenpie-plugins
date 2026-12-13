use serde_json::{Value, json};
use zenpie_plugins_kit::{EMBEDDINGS_PATH, RERANK_PATH, SYSTEMONE_PATH, header_value};

use super::*;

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
    zenpie_decl::validate_status_view(ui.status.as_ref().expect("status")).expect("valid status");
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

    // Unknown third-party model with thinking=true sets capabilities.reasoning=true
    // without fabricating a narrow ["low", "medium", "high"] ladder.
    let unknown_thinking = parse_models_response(
        &oa,
        &json!({
            "data": [
                {"id": "upstage/solar-pro4", "thinking": true},
                {
                    "id": "acme/future-think",
                    "thinking": true,
                    "capabilities": {"tool_call": true}
                }
            ]
        }),
    )
    .expect("unknown thinking");
    assert_eq!(
        unknown_thinking[0]["capabilities"]["reasoning"],
        json!(true)
    );
    assert!(unknown_thinking[0].get("reasoning_efforts").is_none());
    assert_eq!(
        unknown_thinking[1]["capabilities"]["tool_call"],
        json!(true)
    );
    assert_eq!(
        unknown_thinking[1]["capabilities"]["reasoning"],
        json!(true)
    );
    assert!(unknown_thinking[1].get("reasoning_efforts").is_none());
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

    let oa = parse_models_response(
        &mk("openai", "openai", "https://api.openai.com"),
        &json!({"data": [{"id": "gpt-5.2"}, {"id": "gpt-4o-search-preview"}]}),
    )
    .unwrap();
    assert_eq!(
        oa[0]["web_search"]["protocols"],
        json!(["openai_responses"])
    );
    assert_eq!(
        oa[1]["web_search"]["protocols"],
        json!(["openai_responses", "openai_chat"])
    );

    let ant = parse_models_response(
        &mk("anthropic", "anthropic", "https://api.anthropic.com"),
        &json!({"data": [{"id": "claude-sonnet-4-6"}]}),
    )
    .unwrap();
    assert_eq!(ant[0]["web_search"]["protocols"], json!(["anthropic"]));
    assert_eq!(ant[0]["web_search"]["with_function_tools"], json!(true));
}

#[test]
fn media_models_are_unfiltered_with_explicit_media_metadata_and_no_chat_protocols() {
    let oa = builtin("openai").expect("openai");
    let oa_models = parse_models_response(
        &oa,
        &json!({
            "data": [
                {"id": "gpt-5.2"},
                {"id": "dall-e-3"},
                {"id": "gpt-image-1"},
                {"id": "sora-2"},
                {"id": "whisper-1"},
                {"id": "tts-1"},
                {"id": "omni-moderation-latest"}
            ]
        }),
    )
    .expect("openai");
    let ids: Vec<&str> = oa_models.iter().filter_map(|m| m["id"].as_str()).collect();
    assert_eq!(ids, ["gpt-5.2", "dall-e-3", "gpt-image-1", "sora-2"]);
    for img in [&oa_models[1], &oa_models[2]] {
        assert_eq!(img["protocols"], json!(["images"]));
        assert_eq!(img["supported_apis"], json!(["images"]));
        assert_eq!(img["preferred_api"], json!("images"));
        assert_eq!(img["preferred_protocol"], json!("images"));
        assert_eq!(img["capabilities"]["output_modalities"], json!(["image"]));
        assert_eq!(
            img["capabilities"]["output"],
            json!({"text": false, "image": true, "video": false})
        );
        assert_eq!(
            img["web_search"],
            json!({"protocols": [], "with_function_tools": false, "quirks": []})
        );
    }
    let sora = &oa_models[3];
    assert_eq!(sora["protocols"], json!(["videos"]));
    assert_eq!(sora["supported_apis"], json!(["videos"]));
    assert_eq!(sora["preferred_api"], json!("videos"));
    assert_eq!(sora["preferred_protocol"], json!("videos"));
    assert_eq!(sora["capabilities"]["output_modalities"], json!(["video"]));
    assert_eq!(
        sora["capabilities"]["output"],
        json!({"text": false, "image": false, "video": true})
    );
    assert_eq!(
        sora["web_search"],
        json!({"protocols": [], "with_function_tools": false, "quirks": []})
    );

    // Gemini native /v1beta/models preserves Imagen (predict/generateImages) & Veo (predictLongRunning)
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
                    "name": "models/imagen-3.0-generate-002",
                    "displayName": "Imagen 3",
                    "supportedGenerationMethods": ["predict"]
                },
                {
                    "name": "models/imagen-4.0-fast-generate-001",
                    "displayName": "Imagen 4 Fast",
                    "supportedGenerationMethods": ["generateImages"]
                },
                {
                    "name": "models/veo-2.0-generate-001",
                    "displayName": "Veo 2",
                    "supportedGenerationMethods": ["predictLongRunning"]
                },
                {
                    "name": "models/gemini-2.5-flash-tts",
                    "supportedGenerationMethods": ["generateContent"]
                }
            ]
        }),
    )
    .expect("gemini media");
    assert_eq!(gm_models.len(), 3);
    assert_eq!(gm_models[0]["id"], "imagen-3.0-generate-002");
    assert_eq!(gm_models[0]["protocols"], json!(["images"]));
    assert_eq!(gm_models[1]["id"], "imagen-4.0-fast-generate-001");
    assert_eq!(gm_models[1]["protocols"], json!(["images"]));
    assert_eq!(gm_models[2]["id"], "veo-2.0-generate-001");
    assert_eq!(gm_models[2]["protocols"], json!(["videos"]));
    assert_eq!(
        gm_models[2]["capabilities"]["output_modalities"],
        json!(["video"])
    );
}

#[test]
fn canonical_media_routes_and_gemini_imagen_veo_translations() {
    assert_eq!(
        parse_media_route("POST", "/v1/images/generations"),
        Some(MediaRoute::ImageGenerations)
    );
    assert_eq!(
        parse_media_route("POST", "/v1/images/edits"),
        Some(MediaRoute::ImageEdits)
    );
    assert_eq!(
        parse_media_route("POST", "/v1/videos"),
        Some(MediaRoute::VideoCreate)
    );
    assert_eq!(
        parse_media_route(
            "GET",
            "/v1/videos/models%2Fveo-2.0-generate-001%2Foperations%2Fop1"
        ),
        Some(MediaRoute::VideoStatus(
            "models/veo-2.0-generate-001/operations/op1".into()
        ))
    );
    assert_eq!(
        parse_media_route(
            "GET",
            "/v1/videos/models%2Fveo-2.0-generate-001%2Foperations%2Fop1/content"
        ),
        Some(MediaRoute::VideoContent(
            "models/veo-2.0-generate-001/operations/op1".into()
        ))
    );
    assert!(is_allowed_inference_method("GET", "/v1/videos/op1"));
    assert!(is_allowed_inference_method("GET", "/v1/videos/op1/content"));
    assert!(!is_allowed_inference_method("POST", "/v1/videos/op1"));
    assert!(!is_allowed_inference_method("GET", "/v1/videos"));
    assert_eq!(parse_media_route("GET", "/v1/videos/../evil"), None);

    let gm = builtin("gemini").expect("gemini");
    let (img_url, img_body, is_gc) = build_gemini_image_request(
        &gm,
        &json!({
            "model": "imagen-3.0-generate-002",
            "prompt": "a red panda on a skateboard",
            "size": "1280x720",
            "n": 2,
            "resolution": "2K"
        }),
        false,
    )
    .expect("imagen req");
    assert!(!is_gc);
    assert_eq!(
        img_url,
        "https://generativelanguage.googleapis.com/v1beta/models/imagen-3.0-generate-002:predict"
    );
    assert_eq!(
        img_body["instances"][0]["prompt"],
        "a red panda on a skateboard"
    );
    assert_eq!(img_body["parameters"]["sampleCount"], 2);
    assert_eq!(img_body["parameters"]["aspectRatio"], "16:9");
    assert_eq!(img_body["parameters"]["imageSize"], "2K");

    let img_resp = translate_gemini_image_response(
        "imagen-3.0-generate-002",
        &json!({
            "predictions": [
                {"bytesBase64Encoded": "iVBORw0KGgo=", "mimeType": "image/png", "prompt": "revised"}
            ]
        }),
        false,
    )
    .expect("imagen resp");
    assert_eq!(img_resp["model"], "imagen-3.0-generate-002");
    assert_eq!(img_resp["data"][0]["b64_json"], "iVBORw0KGgo=");
    assert_eq!(img_resp["data"][0]["mime_type"], "image/png");
    assert_eq!(img_resp["data"][0]["revised_prompt"], "revised");

    // Gemini Veo create / poll / content URL
    let (veo_url, veo_body) = build_gemini_veo_create_request(
        &gm,
        &json!({
            "model": "veo-2.0-generate-001",
            "prompt": "ocean waves at sunset",
            "seconds": 6,
            "size": "1280x720",
            "input_reference": {"image_url": "data:image/png;base64,AAAA"}
        }),
    )
    .expect("veo req");
    assert_eq!(
        veo_url,
        "https://generativelanguage.googleapis.com/v1beta/models/veo-2.0-generate-001:predictLongRunning"
    );
    assert_eq!(veo_body["parameters"]["durationSeconds"], 6);
    assert_eq!(veo_body["parameters"]["aspectRatio"], "16:9");
    assert_eq!(
        veo_body["instances"][0]["image"]["bytesBase64Encoded"],
        "AAAA"
    );

    let created = translate_gemini_veo_create_response(
        "veo-2.0-generate-001",
        &json!({"name": "models/veo-2.0-generate-001/operations/op-42"}),
    )
    .expect("veo create");
    assert_eq!(
        created["id"],
        "models/veo-2.0-generate-001/operations/op-42"
    );
    assert_eq!(created["status"], "queued");
    assert_eq!(created["model"], "veo-2.0-generate-001");

    assert_eq!(
        gemini_veo_operation_url(&gm, "models/veo-2.0-generate-001/operations/op-42").expect("url"),
        "https://generativelanguage.googleapis.com/v1beta/models/veo-2.0-generate-001/operations/op-42"
    );

    let done = translate_gemini_veo_status_response(
        "models/veo-2.0-generate-001/operations/op-42",
        &json!({
            "name": "models/veo-2.0-generate-001/operations/op-42",
            "done": true,
            "response": {
                "generateVideoResponse": {
                    "generatedSamples": [
                        {"video": {"uri": "https://generativelanguage.googleapis.com/v1beta/files/vid123:download"}}
                    ]
                }
            }
        }),
    );
    assert_eq!(done["status"], "completed");
    assert_eq!(done["model"], "veo-2.0-generate-001");
    assert_eq!(
        gemini_video_download_url(done["video_url"].as_str().unwrap()).expect("dl"),
        "https://generativelanguage.googleapis.com/v1beta/files/vid123:download?alt=media"
    );

    let failed = translate_gemini_veo_status_response(
        "models/veo-2.0-generate-001/operations/op-43",
        &json!({"done": true, "error": {"message": "safety filter"}}),
    );
    assert_eq!(failed["status"], "failed");
    assert_eq!(failed["error"]["message"], "safety filter");

    // Gemini Nano Banana / google/gemini-*-image multimodal routing & catalog reporting
    let (nb_url, nb_body, is_gc) = build_gemini_image_request(
        &gm,
        &json!({
            "model": "google/gemini-nano-banana-3",
            "prompt": "a golden banana",
            "resolution": "2k",
            "size": "16:9",
            "images": [{"image_url": "https://cdn.example.com/ref.png"}]
        }),
        true,
    )
    .expect("nano banana req");
    assert!(is_gc);
    assert_eq!(
        nb_url,
        "https://generativelanguage.googleapis.com/v1beta/models/gemini-nano-banana-3:generateContent"
    );
    assert_eq!(
        nb_body["generationConfig"]["imageConfig"]["imageSize"],
        "2K"
    );
    assert_eq!(
        nb_body["contents"][0]["parts"][1]["fileData"]["fileUri"],
        "https://cdn.example.com/ref.png"
    );

    let nb_models = parse_models_response(
        &gm,
        &json!({
            "models": [{
                "name": "models/gemini-nano-banana-3",
                "displayName": "Gemini Nano Banana 3",
                "supportedGenerationMethods": ["generateContent"]
            }]
        }),
    )
    .expect("gemini catalog");
    assert_eq!(nb_models.len(), 1);
    assert_eq!(
        nb_models[0]["capabilities"]["output_modalities"],
        json!(["text", "image"])
    );
    assert_eq!(nb_models[0]["capabilities"]["output"]["image"], true);
}

#[test]
fn presets_payload_lists_builtins_templates_and_decl_table() {
    let payload = list_presets_payload();
    assert_eq!(payload["ok"], true);
    let builtins = payload["builtins"].as_array().expect("builtins");
    let templates = payload["templates"].as_array().expect("templates");
    let presets = payload["presets"].as_array().expect("presets");
    assert_eq!(builtins.len(), 3);
    assert_eq!(templates.len(), 4);
    assert_eq!(presets.len(), 7);
    assert_eq!(builtins[0]["id"], "openai");
    assert_eq!(templates[0]["id"], "deepseek");

    let ui = describe(&json!({}));
    assert_eq!(ui["presets"].as_array().expect("ui presets").len(), 7);
    let decl_node: zenpie_decl::DeclNode =
        serde_json::from_value(payload["decl"].clone()).expect("decl node");
    zenpie_decl::validate_tree(&decl_node).expect("valid preset decl");
}
