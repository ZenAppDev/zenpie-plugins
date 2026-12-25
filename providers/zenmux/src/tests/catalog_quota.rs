use serde_json::{Value, json};
use zenpie_plugins_kit::{header, header_value};

use crate::*;

#[test]
fn family_protocol_preferences_follow_zenmux_rules() {
    assert_eq!(family_preferred_api("google/gemini-2.5-pro"), "gemini");
    assert_eq!(family_preferred_api("google/gemini-4-neon"), "gemini");
    assert_eq!(
        family_preferred_api("google/gemma-4-31b-it"),
        "chat.completions"
    );
    assert_eq!(
        family_preferred_api("anthropic/claude-sonnet-4.5"),
        "messages"
    );
    assert_eq!(family_preferred_api("minimax/minimax-m3"), "messages");
    assert_eq!(family_preferred_api("minimax/minimax-m4"), "messages");
    assert_eq!(
        family_preferred_api("minimax/minimax-m2-her"),
        "chat.completions"
    );
    assert_eq!(family_preferred_api("openai/gpt-5"), "responses");
    assert_eq!(family_preferred_api("openai/gpt-5.3-codex"), "responses");
    assert_eq!(
        family_preferred_api("openai/chatgpt-4o-latest"),
        "responses"
    );
    assert_eq!(family_preferred_api("openai/o3-mini"), "responses");
    assert_eq!(family_preferred_api("openai/o1"), "responses");
    assert_eq!(
        family_preferred_api("deepseek/deepseek-chat"),
        "chat.completions"
    );

    // 在模型声明支持的 API 里按家族偏好回退
    assert_eq!(
        select_preferred_api("openai/gpt-4o", Some(&["chat.completions".to_string()])),
        Some("chat.completions")
    );
    assert_eq!(
        select_preferred_api("google/gemini-3-pro-image", Some(&["gemini".to_string()])),
        Some("gemini")
    );
    assert_eq!(
        select_preferred_api("bfl/flux-3-image", Some(&["imagen".to_string()])),
        None
    );

    assert_eq!(api_to_protocol("chat.completions"), Some("openai"));
    assert_eq!(api_to_protocol("responses"), Some("openai_responses"));
    assert_eq!(api_to_protocol("messages"), Some("anthropic"));
    assert_eq!(api_to_protocol("gemini"), Some("gemini"));
    assert_eq!(api_to_protocol("imagen"), None);

    assert_eq!(
        protocols_for_apis(&["chat.completions".into()]),
        vec!["openai"]
    );
    assert_eq!(
        protocols_for_apis(&["responses".into()]),
        vec!["openai_responses"]
    );
    assert_eq!(
        protocols_for_apis(&[
            "responses".into(),
            "chat.completions".into(),
            "responses".into()
        ]),
        vec!["openai", "openai_responses"]
    );
    assert_eq!(
        protocols_for_apis(&[
            "gemini".into(),
            "messages".into(),
            "responses".into(),
            "chat.completions".into()
        ]),
        vec!["openai", "openai_responses", "anthropic", "gemini"]
    );
}

#[test]
fn catalog_merges_models_with_frontend_details_and_plan_pricing() {
    let models_body = json!({
        "object": "list",
        "data": [
            {
                "id": "google/gemini-4-neon",
                "display_name": "Google: Gemini 4 Neon",
                "input_modalities": ["text", "image", "file"],
                "output_modalities": ["text"],
                "capabilities": {"reasoning": true},
                "context_length": 1048576,
                "max_tokens": 65536,
                "pricings": {
                    "prompt": [{"value": 3, "unit": "perMTokens", "currency": "USD"}],
                    "completion": [{"value": 15, "unit": "perMTokens", "currency": "USD"}],
                    "input_cache_read": [{"value": 0.15, "unit": "perMTokens", "currency": "USD"}],
                    "input_cache_write": [{"value": 3.75, "unit": "perMTokens", "currency": "USD"}]
                }
            },
            {
                "id": "openai/gpt-5.3-codex",
                "output_modalities": ["text"],
                "context_length": 400000
            },
            {
                "id": "alibaba/happywan",
                "output_modalities": ["video"]
            },
            {
                "id": "no-vendor"
            }
        ]
    });
    let details_body = json!({
        "success": true,
        "data": [
            {
                "slug": "google/gemini-4-neon",
                "name": "Gemini 4 Neon",
                "input_modalities": ["text", "image"],
                "output_modalities": ["text"],
                "context_length": 1048576,
                "max_completion_tokens": 65536,
                "supports_reasoning": 3,
                "endpoints": [
                    {"suitable_api": "gemini,chat.completions,messages,responses"}
                ]
            },
            {
                "slug": "openai/gpt-5.3-codex",
                "name": "OpenAI: GPT-5.3 Codex",
                "input_modalities": ["text"],
                "output_modalities": ["text"],
                "context_length": 400000,
                "max_completion_tokens": 128000,
                "supports_reasoning": 2,
                "pricing_prompt": "1.25",
                "pricing_completion": "10",
                "endpoints": [
                    {"suitable_api": "responses,chat.completions,messages"}
                ]
            },
            {
                "slug": "google/gemini-3-pro-image",
                "name": "Google: Gemini 3 Pro Image",
                "input_modalities": ["text", "image"],
                "output_modalities": ["image", "text"],
                "context_length": 65536,
                "max_completion_tokens": 8192,
                "supports_reasoning": 0,
                "endpoints": [
                    {
                        "suitable_api": "gemini",
                        "variable_pricings": "[{\"feeItemCode\":\"image_output\",\"feeRecords\":[{\"feeRate\":\"0.12\"}]}]"
                    }
                ]
            },
            {
                "slug": "bfl/flux-3-image",
                "name": "Flux 3",
                "output_modalities": ["image"],
                "endpoints": [{"suitable_api": "imagen"}]
            }
        ]
    });

    let payg = catalog_models(&models_body, Some(&details_body), &PAYG, None);
    let ids: Vec<&str> = payg.iter().map(|m| m["id"].as_str().expect("id")).collect();
    assert_eq!(
        ids,
        [
            "alibaba/happywan",
            "bfl/flux-3-image",
            "google/gemini-3-pro-image",
            "google/gemini-4-neon",
            "openai/gpt-5.3-codex",
        ]
    );
    let by_id = |id: &str| {
        payg.iter()
            .find(|m| m["id"].as_str() == Some(id))
            .expect("model")
    };

    let gemini = by_id("google/gemini-4-neon");
    assert_eq!(gemini["preferred_api"], "gemini");
    assert_eq!(gemini["preferred_protocol"], "gemini");
    assert_eq!(
        gemini["protocols"],
        json!(["openai", "openai_responses", "anthropic", "gemini"])
    );
    assert_eq!(
        gemini["limit"],
        json!({"context": 1048576, "output": 65536})
    );
    assert_eq!(gemini["capabilities"]["reasoning"], true);
    assert_eq!(gemini["capabilities"]["tool_call"], true);
    assert_eq!(gemini["capabilities"]["attachment"], true);
    assert_eq!(
        gemini["cost"],
        json!({"input": 3.0, "output": 15.0, "cache": {"read": 0.15, "write": 3.75}})
    );

    // 从前端详情补齐 max_tokens、display_name、supports_reasoning 与扁平单价
    let codex = by_id("openai/gpt-5.3-codex");
    assert_eq!(codex["display_name"], "OpenAI: GPT-5.3 Codex");
    assert_eq!(codex["preferred_api"], "responses");
    assert_eq!(codex["preferred_protocol"], "openai_responses");
    assert_eq!(
        codex["protocols"],
        json!(["openai", "openai_responses", "anthropic"])
    );
    assert_eq!(codex["limit"], json!({"context": 400000, "output": 128000}));
    assert_eq!(codex["capabilities"]["reasoning"], true);
    assert_eq!(
        codex["cost"],
        json!({"input": 1.25, "output": 10.0, "cache": {}})
    );

    // 纯视频与纯图像模型分别上报 videos / images 协议与对应输出模态
    let wan = by_id("alibaba/happywan");
    assert_eq!(wan["protocols"], json!(["videos"]));
    assert_eq!(wan["preferred_protocol"], "videos");
    assert_eq!(wan["capabilities"]["output_modalities"], json!(["video"]));
    assert_eq!(wan["capabilities"]["output"]["video"], true);

    let flux = by_id("bfl/flux-3-image");
    assert_eq!(flux["protocols"], json!(["images"]));
    assert_eq!(flux["preferred_protocol"], "images");
    assert_eq!(flux["capabilities"]["output_modalities"], json!(["image"]));
    assert_eq!(flux["capabilities"]["output"]["image"], true);

    // 仅在前端详情里的 Gemini 图像对话模型：支持 gemini 协议、无 tool_call、因含媒体费不输出 cost，且上报 image 输出模态
    let img = by_id("google/gemini-3-pro-image");
    assert_eq!(img["protocols"], json!(["gemini"]));
    assert_eq!(img["capabilities"]["tool_call"], false);
    assert_eq!(img["capabilities"]["output"]["image"], true);
    assert_eq!(img["capabilities"]["output"]["text"], true);
    assert!(img.get("cost").is_none());

    // Builder Plan 不输出单价
    let builder = catalog_models(&models_body, Some(&details_body), &BUILDER, None);
    assert!(builder.iter().all(|m| m.get("cost").is_none()));

    // 白名单过滤
    let filtered = catalog_models(
        &models_body,
        Some(&details_body),
        &BUILDER,
        Some(&["google/gemini-4-neon".to_string()]),
    );
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0]["id"], "google/gemini-4-neon");
    assert!(catalog_models(&models_body, Some(&details_body), &BUILDER, Some(&[])).is_empty());
}

#[test]
fn catalog_models_without_details_keeps_chat_media_and_passthrough_models() {
    let body = json!({"object": "list", "data": [
        {"id": "anthropic/claude-sonnet-4.5", "output_modalities": ["text"]},
        {"id": "alibaba/happywan", "output_modalities": ["video"]},
        {"id": "openai/text-embedding-3-large", "output_modalities": ["embeddings"]},
        {"id": "openai/gpt-4o-audio-preview", "output_modalities": ["text", "audio"]},
        {"id": "no-modalities"}
    ]});
    let models = catalog_models(&body, None, &BUILDER, None);
    let ids: Vec<&str> = models
        .iter()
        .map(|m| m["id"].as_str().expect("id"))
        .collect();
    assert_eq!(
        ids,
        [
            "alibaba/happywan",
            "anthropic/claude-sonnet-4.5",
            "openai/gpt-4o-audio-preview",
            "openai/text-embedding-3-large",
        ]
    );
    let claude = models
        .iter()
        .find(|m| m["id"] == "anthropic/claude-sonnet-4.5")
        .expect("claude");
    assert_eq!(claude["preferred_api"], "messages");
    assert!(claude.get("supported_apis").is_none());
    assert!(catalog_models(&json!({}), None, &BUILDER, None).is_empty());
    assert!(catalog_models(&json!({"data": "oops"}), None, &BUILDER, None).is_empty());
}

#[test]
fn pricing_rejects_tiered_conditional_or_media_fees() {
    // 条件阶梯价不可表示为单一单价
    let tiered = json!({
        "prompt": [
            {"value": 2, "unit": "perMTokens", "currency": "USD", "conditions": {"prompt_tokens": {"lte": 128000}}},
            {"value": 4, "unit": "perMTokens", "currency": "USD", "conditions": {"prompt_tokens": {"gt": 128000}}}
        ],
        "completion": [{"value": 10, "unit": "perMTokens", "currency": "USD"}]
    });
    assert!(model_cost(Some(&tiered), None, &[]).is_none());

    // 5 分钟与 1 小时缓存写入价格不同 → 不可表示
    let split_cache = json!({
        "prompt": [{"value": 3, "unit": "perMTokens", "currency": "USD"}],
        "completion": [{"value": 15, "unit": "perMTokens", "currency": "USD"}],
        "input_cache_write_5_min": [{"value": 3.75, "unit": "perMTokens", "currency": "USD"}],
        "input_cache_write_1_h": [{"value": 6.0, "unit": "perMTokens", "currency": "USD"}]
    });
    assert!(model_cost(Some(&split_cache), None, &[]).is_none());

    // 只有 5 分钟缓存写入价时可以表示
    let single_cache = json!({
        "prompt": [{"value": 3, "unit": "perMTokens", "currency": "USD"}],
        "completion": [{"value": 15, "unit": "perMTokens", "currency": "USD"}],
        "input_cache_write_5_min": [{"value": 3.75, "unit": "perMTokens", "currency": "USD"}]
    });
    assert_eq!(
        model_cost(Some(&single_cache), None, &[]),
        Some(json!({"input": 3.0, "output": 15.0, "cache": {"write": 3.75}}))
    );
}

#[test]
fn allowlist_settings_are_parsed_and_validated() {
    assert_eq!(parse_allowlist(&json!({}), &BUILDER).expect("empty"), None);
    assert_eq!(
        parse_allowlist(
            &json!({"builder": {"models": ["google/gemini-2.5-pro", "anthropic/claude-sonnet-4.5"]}}),
            &BUILDER
        )
        .expect("builder"),
        Some(vec![
            "google/gemini-2.5-pro".to_string(),
            "anthropic/claude-sonnet-4.5".to_string(),
        ])
    );
    assert_eq!(
        parse_allowlist(&json!({"zenmux-payg": {"models": []}}), &PAYG).expect("empty list"),
        Some(vec![])
    );
    assert!(parse_allowlist(&json!({"builder": {"models": ["bad-id"]}}), &BUILDER).is_err());
    assert!(parse_allowlist(&json!({"builder": {"models": "nope"}}), &BUILDER).is_err());
}

#[test]
fn quota_views_normalize_management_responses() {
    let data = json!({
        "plan": {"tier": "ultra", "amount_usd": 200, "interval": "month", "expires_at": "2026-04-12T08:26:56.000Z"},
        "currency": "usd",
        "base_usd_per_flow": 0.03283,
        "effective_usd_per_flow": 0.03283,
        "account_status": "healthy",
        "quota_5_hour": {
            "usage_percentage": 0.0715, "resets_at": "2026-03-24T08:35:09.000Z", "remaining_resets": 1,
            "max_flows": 800, "used_flows": 57.2, "remaining_flows": 742.8,
            "used_value_usd": 1.88, "max_value_usd": 26.27
        },
        "quota_7_day": {
            "usage_percentage": 0.0673, "resets_at": "2026-03-26T02:15:05.000Z",
            "max_flows": 6182, "used_flows": 416.11, "remaining_flows": 5765.89,
            "used_value_usd": 13.66, "max_value_usd": 202.99
        },
        "quota_monthly": {"max_flows": 34560, "max_value_usd": 1134.33}
    });
    let builder = quota_view(&BUILDER, &data).expect("builder");
    assert_eq!(builder["plan"], "zenmux-builder");
    assert_eq!(builder["label"], "ZenMux Builder Plan");
    assert_eq!(builder["tier"], "ultra");
    assert_eq!(builder["unit"], "Flows");
    assert_eq!(builder["account_status"], "healthy");
    assert_eq!(builder["healthy"], true);
    assert!(builder.get("warning").is_none());
    assert_eq!(builder["expires_at"], "2026-04-12T08:26:56.000Z");
    let w = builder["windows"].as_array().expect("windows");
    assert_eq!(w.len(), 3);
    assert_eq!(w[0]["name"], "5 小时");
    assert_eq!(w[0]["remaining_resets"], 1);
    assert!((w[0]["usage_percent"].as_f64().expect("pct") - 7.15).abs() < 1e-6);
    assert_eq!(w[1]["name"], "7 天");
    assert!((w[1]["usage_percent"].as_f64().expect("pct") - 6.73).abs() < 1e-6);
    assert_eq!(
        w[2],
        json!({"name": "本月", "limit": 34560.0, "aside": false})
    );

    // 非健康账户带 warning（覆盖官方文档全部异常状态），且缺 usage_percentage 时按 used/limit 计算百分比
    for status in ["monitored", "abusive", "suspended", "banned"] {
        let mut unhealthy_data = data.clone();
        unhealthy_data["account_status"] = json!(status);
        unhealthy_data["quota_5_hour"]
            .as_object_mut()
            .expect("obj")
            .remove("usage_percentage");
        let unhealthy = quota_view(&BUILDER, &unhealthy_data).expect("unhealthy");
        assert_eq!(unhealthy["healthy"], false, "{status}");
        assert_eq!(unhealthy["account_status"], status);
        assert!(unhealthy["warning"].as_str().is_some_and(|s| !s.is_empty()));
        assert!(
            (unhealthy["windows"][0]["usage_percent"]
                .as_f64()
                .expect("pct")
                - (57.2 / 800.0 * 100.0))
                .abs()
                < 1e-6
        );
    }

    // Free 套餐：无 expires_at / 窗口尚未启动（resets_at 为 null）/ remaining_resets 为 0 / 无有效月度上限
    let free_data = json!({
        "plan": {"tier": "free", "amount_usd": 0, "interval": "month", "expires_at": null},
        "currency": "usd",
        "account_status": "healthy",
        "quota_5_hour": {"usage_percentage": 0.0, "resets_at": null, "remaining_resets": 0, "max_flows": 5, "used_flows": 0},
        "quota_7_day": {"usage_percentage": 0.0, "resets_at": null, "max_flows": 20, "used_flows": 0},
        "quota_monthly": {"max_flows": 0}
    });
    let free = quota_view(&BUILDER, &free_data).expect("free");
    assert_eq!(free["tier"], "free");
    assert_eq!(free["healthy"], true);
    assert!(free["expires_at"].is_null());
    let fw = free["windows"].as_array().expect("free windows");
    assert_eq!(fw.len(), 2, "月度 max_flows == 0 时不展示冗余本月上限行");
    assert!(fw[0]["resets_at"].is_null());
    assert_eq!(fw[0]["remaining_resets"], 0);

    // 空白 tier / 非法 usage_percentage / 缺窗口一律拒绝
    assert!(quota_view(&BUILDER, &json!({"plan": {"tier": "   "}})).is_err());
    let mut bad_pct = data.clone();
    bad_pct["quota_5_hour"]["usage_percentage"] = json!(-0.1);
    assert!(quota_view(&BUILDER, &bad_pct).is_err());
    let err = quota_view(&BUILDER, &json!({"plan": {"tier": "pro"}})).expect_err("缺窗口");
    assert_eq!(err.code, "internal");
    assert!(quota_view(&BUILDER, &Value::Null).is_err());

    // PAYG 余额校验 currency == "usd"（大小写不敏感）且允许有限负数透支并标记告警
    let payg = quota_view(
        &PAYG,
        &json!({"currency": "usd", "total_credits": 482.74, "top_up_credits": 35.0, "bonus_credits": 447.74}),
    )
    .expect("payg");
    assert_eq!(
        payg,
        json!({
            "status": "ok",
            "plan": "zenmux-payg", "label": "ZenMux Pay As You Go", "currency": "usd",
            "balance": 482.74, "display": "$482.7400", "top_up": 35.0, "bonus": 447.74, "windows": []
        })
    );
    let payg_upper = quota_view(&PAYG, &json!({"currency": "USD", "total_credits": 12.5}))
        .expect("uppercase USD");
    assert_eq!(payg_upper["currency"], "usd");
    assert_eq!(payg_upper["display"], "$12.5000");
    assert!(payg_upper["top_up"].is_null());
    assert!(payg_upper["bonus"].is_null());

    let overdraft =
        quota_view(&PAYG, &json!({"currency": "usd", "total_credits": -1.25})).expect("overdraft");
    assert_eq!(overdraft["balance"], -1.25);
    assert_eq!(overdraft["display"], "-$1.2500");
    assert_eq!(overdraft["healthy"], false);
    assert!(
        overdraft["warning"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty())
    );
    assert!(quota_view(&PAYG, &json!({"currency": "usd"})).is_err());
    assert!(quota_view(&PAYG, &json!({"currency": "cny", "total_credits": 10.0})).is_err());
    assert!(quota_view(&PAYG, &json!({"total_credits": 10.0})).is_err());
}

#[test]
fn passthrough_paths_and_catalog_metadata_are_preserved() {
    let primary_api = api_base_for(EndpointDomain::Primary.display_host());
    assert_eq!(
        upstream_url_for(PRIMARY_DOMAIN, EMBEDDINGS_PATH).as_deref(),
        Some(format!("{primary_api}/embeddings").as_str())
    );
    assert_eq!(
        upstream_url_for(PRIMARY_DOMAIN, RERANK_PATH).as_deref(),
        Some(format!("{primary_api}/rerank").as_str())
    );
    assert_eq!(
        upstream_url_for(PRIMARY_DOMAIN, SYSTEMONE_PATH).as_deref(),
        Some(format!("{primary_api}/systemone").as_str())
    );
    assert_eq!(
        upstream_url_for(PRIMARY_DOMAIN, "/v1/embeddings?foo=1"),
        None
    );

    let client = json!([
        header("x-api-key", "zpk_gateway_key"),
        header("content-type", "application/json"),
        header("User-Agent", "zenpie-rag/1.0"),
    ]);
    for path in [EMBEDDINGS_PATH, RERANK_PATH, SYSTEMONE_PATH] {
        let hdrs = Value::Array(auth_headers(&client, "sk-ai-v1-up", path));
        assert_eq!(
            header_value(&hdrs, "authorization").as_deref(),
            Some("Bearer sk-ai-v1-up")
        );
        assert!(header_value(&hdrs, "x-api-key").is_none());
        assert!(header_value(&hdrs, "anthropic-version").is_none());
        assert_eq!(
            header_value(&hdrs, "user-agent").as_deref(),
            Some("zenpie-rag/1.0")
        );
    }

    let models_body = json!({
        "object": "list",
        "data": [
            {"id": "openai/text-embedding-3-large", "output_modalities": ["embeddings"]},
            {"id": "baai/bge-reranker-v2-m3", "output_modalities": ["rerank"]},
            {"id": "typesafe/jev-router-v1", "output_modalities": ["decision"]},
            {"id": "alibaba/happywan", "output_modalities": ["video"]}
        ]
    });
    let details_body = json!({
        "success": true,
        "data": [
            {
                "slug": "openai/text-embedding-3-large",
                "name": "OpenAI: Text Embedding 3 Large",
                "output_modalities": ["embeddings"],
                "supports_reasoning": 1,
                "endpoints": [{"suitable_api": "embeddings"}]
            },
            {
                "slug": "baai/bge-reranker-v2-m3",
                "name": "BAAI: BGE Reranker v2 M3",
                "endpoints": [{"suitable_api": "rerank"}]
            },
            {
                "slug": "typesafe/jev-router-v1",
                "name": "TypeSafe: Jev Router v1",
                "output_modalities": ["decision"],
                "endpoints": [{"suitable_api": "decisions"}]
            }
        ]
    });

    let out = catalog_models(&models_body, Some(&details_body), &PAYG, None);
    assert_eq!(out.len(), 4);
    fn find<'a>(list: &'a [Value], id: &str) -> &'a Value {
        list.iter()
            .find(|m| m["id"].as_str() == Some(id))
            .expect("model")
    }
    let embedding = find(&out, "openai/text-embedding-3-large");
    assert_eq!(embedding["protocols"], json!(["embeddings"]));
    assert_eq!(embedding["supported_apis"], json!(["embeddings"]));
    assert_eq!(embedding["preferred_protocol"], "embeddings");
    assert_eq!(embedding["capabilities"]["reasoning"], false);
    assert!(embedding.get("reasoning_efforts").is_none());

    let rerank = find(&out, "baai/bge-reranker-v2-m3");
    assert_eq!(rerank["protocols"], json!(["rerank"]));
    assert_eq!(rerank["supported_apis"], json!(["rerank"]));

    let systemone = find(&out, "typesafe/jev-router-v1");
    assert_eq!(systemone["protocols"], json!(["systemone"]));
    assert_eq!(systemone["supported_apis"], json!(["decisions"]));

    let video = find(&out, "alibaba/happywan");
    assert_eq!(video["protocols"], json!(["videos"]));
    assert_eq!(video["capabilities"]["output"]["video"], true);

    // 详情接口离线时仍保留 `/api/v1/models` 中的透传与媒体模型
    let offline = catalog_models(&models_body, None, &BUILDER, None);
    assert_eq!(offline.len(), 4);
    assert_eq!(
        find(&offline, "openai/text-embedding-3-large")["protocols"],
        json!(["embeddings"])
    );
    assert_eq!(
        find(&offline, "baai/bge-reranker-v2-m3")["protocols"],
        json!(["rerank"])
    );
    assert_eq!(
        find(&offline, "typesafe/jev-router-v1")["protocols"],
        json!(["systemone"])
    );
    assert_eq!(
        find(&offline, "alibaba/happywan")["protocols"],
        json!(["videos"])
    );
}

#[test]
fn media_classification_avoids_vision_false_positives_and_handles_vertex_refs() {
    // Vision chat model with bare `modalities: ["text", "image"]` and `output_modalities: ["text"]`
    // MUST NOT be misclassified as an image generation model.
    let models_body = json!({
        "data": [
            {
                "id": "openai/gpt-4o",
                "modalities": ["text", "image"],
                "output_modalities": ["text"]
            },
            {
                "id": "acme/hybrid-img",
                "output_modalities": ["text", "image"]
            }
        ]
    });
    let details_body = json!({
        "success": true,
        "data": [
            {
                "slug": "acme/hybrid-img",
                "output_modalities": ["text", "image"],
                "endpoints": [{"suitable_api": "images"}]
            }
        ]
    });
    let catalog = catalog_models(&models_body, Some(&details_body), &PAYG, None);
    let gpt4o = catalog.iter().find(|m| m["id"] == "openai/gpt-4o").unwrap();
    assert_eq!(gpt4o["capabilities"]["output"]["image"], false);
    assert_eq!(gpt4o["capabilities"]["output_modalities"], json!(["text"]));

    let hybrid = catalog
        .iter()
        .find(|m| m["id"] == "acme/hybrid-img")
        .unwrap();
    assert_eq!(hybrid["protocols"], json!(["images"]));
    assert_eq!(hybrid["preferred_protocol"], "images");
    assert_eq!(
        hybrid["capabilities"]["output_modalities"],
        json!(["text", "image"])
    );

    // Vertex request handles https:// reference image via fileData, lowercase resolution "2k", and rejects bad refs
    let (url, body) = build_vertex_gemini_image_request(
        &json!({
            "model": "google/gemini-nano-banana-3",
            "prompt": "edit this",
            "resolution": "2k",
            "size": "4:5",
            "images": [
                {"image_url": "https://cdn.example.com/in.jpg"},
                {"image_url": "data:image/png;base64,AAAA"}
            ]
        }),
        true,
    )
    .expect("vertex edit req");
    assert!(url.ends_with("/publishers/google/models/gemini-nano-banana-3:generateContent"));
    assert_eq!(body["generationConfig"]["imageConfig"]["imageSize"], "2K");
    assert_eq!(
        body["generationConfig"]["imageConfig"]["aspectRatio"],
        "4:5"
    );
    assert_eq!(
        body["contents"][0]["parts"][1]["fileData"]["fileUri"],
        "https://cdn.example.com/in.jpg"
    );
    assert_eq!(
        body["contents"][0]["parts"][1]["fileData"]["mimeType"],
        "image/jpeg"
    );
    assert_eq!(
        body["contents"][0]["parts"][2]["inlineData"]["data"],
        "AAAA"
    );
    assert!(
        build_vertex_gemini_image_request(
            &json!({
                "model": "google/gemini-nano-banana-3",
                "prompt": "edit",
                "images": ["/local/file.png"]
            }),
            true,
        )
        .is_err()
    );

    // Response translation keeps revised_prompt even when inlineData precedes text
    let translated = translate_vertex_gemini_image_response(
        "google/gemini-nano-banana-3",
        &json!({
            "candidates": [{
                "content": {
                    "parts": [
                        {"inlineData": {"mimeType": "image/webp", "data": "UklGRg=="}},
                        {"text": "Trailing description"}
                    ]
                }
            }]
        }),
    )
    .expect("translate");
    assert_eq!(translated["data"][0]["b64_json"], "UklGRg==");
    assert_eq!(translated["data"][0]["mime_type"], "image/webp");
    assert_eq!(
        translated["data"][0]["revised_prompt"],
        "Trailing description"
    );
}
