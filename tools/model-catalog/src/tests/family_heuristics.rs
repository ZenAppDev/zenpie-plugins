//! 同家族模型启发式补齐、零假阳性安全护栏、智能 ETag 刷新与 `has_catalog_misses` 单元测试。

use serde_json::{Value, json};
use zenpie_plugin::PluginError;

use super::MemoryIo;
use crate::catalog::{
    DEFAULT_TTL_SECS, FORCE_MIN_INTERVAL_SECS, HttpStreamOutcome, catalog_status, refresh_catalog,
    save_catalog_snapshot,
};
use crate::enrich::enrich_catalog;
use crate::keys::{base_family_from_kin, cmp_version_tuple, versionless_kin_and_version};
use crate::matrix::{OfflineReasoningProfile, offline_reasoning_profile};
use crate::parser::parse_models_dev_slice;

fn by_id(arr: &[Value], id: &str) -> Value {
    arr.iter().find(|m| m["id"] == id).cloned().expect(id)
}

#[test]
fn versionless_kin_and_base_family_handle_prefixed_versions_and_variants() {
    assert_eq!(
        versionless_kin_and_version("deepseek-v4-flash"),
        Some(("deepseek-v-flash".into(), vec![4, 0]))
    );
    assert_eq!(
        versionless_kin_and_version("deepseek-v4.1-flash"),
        Some(("deepseek-v-flash".into(), vec![4, 1]))
    );
    assert_eq!(
        versionless_kin_and_version("deepseek-v4-flash-0731"),
        Some(("deepseek-v-flash".into(), vec![4, 0]))
    );
    assert_eq!(
        versionless_kin_and_version("deepseek-v3.2"),
        Some(("deepseek-v".into(), vec![3, 2]))
    );
    assert_eq!(
        versionless_kin_and_version("minimax-m2.5"),
        Some(("minimax-m".into(), vec![2, 5]))
    );
    assert_eq!(
        versionless_kin_and_version("kimi-k3"),
        Some(("kimi-k".into(), vec![3, 0]))
    );
    assert_eq!(
        versionless_kin_and_version("qwen3.5-plus"),
        Some(("qwen-plus".into(), vec![3, 5]))
    );
    assert_eq!(
        versionless_kin_and_version("o4-mini"),
        Some(("o-mini".into(), vec![4, 0]))
    );
    // `4o` 属于数字在前后缀，绝不拆作版本号
    assert_eq!(versionless_kin_and_version("gpt-4o"), None);

    assert_eq!(
        base_family_from_kin("deepseek-v-flash").as_deref(),
        Some("deepseek-v")
    );
    assert_eq!(
        base_family_from_kin("gemini-flash-lite").as_deref(),
        Some("gemini")
    );
    assert_eq!(base_family_from_kin("claude-sonnet"), None);
    assert_eq!(cmp_version_tuple(&[4], &[4, 0]), std::cmp::Ordering::Equal);
    assert_eq!(
        cmp_version_tuple(&[4, 0], &[4, 1]),
        std::cmp::Ordering::Less
    );
}

#[test]
fn deepseek_v4_minor_versions_on_zenmux_inherit_before_models_dev_updates() {
    // 1. models.dev 仅有 zenmux 下的 deepseek-v4-flash（尚无 deepseek-v4.1-flash），优先精确同族兄弟
    let io = MemoryIo::default();
    let catalog_json = json!({
        "deepseek": {
            "models": {
                "deepseek-v3.2": {
                    "id": "deepseek-v3.2",
                    "limit": {"context": 128000, "output": 8192},
                    "modalities": {"input": ["text"], "output": ["text"]},
                    "cost": {"input": 0.28, "output": 0.42},
                    "release_date": "2025-12-01",
                    "tool_call": true,
                    "reasoning": true,
                    "reasoning_options": [{"type": "toggle"}]
                }
            }
        },
        "zenmux": {
            "models": {
                "deepseek/deepseek-v4-flash": {
                    "id": "deepseek/deepseek-v4-flash",
                    "limit": {"context": 131072, "output": 32768},
                    "modalities": {"input": ["text", "image"], "output": ["text"]},
                    "cost": {"input": 0.10, "output": 0.30},
                    "release_date": "2026-06-01",
                    "tool_call": true,
                    "attachment": true,
                    "reasoning": true,
                    "reasoning_options": [
                        {"type": "effort", "values": ["none", "low", "high", "max"]}
                    ]
                }
            }
        }
    });
    let parsed =
        parse_models_dev_slice(&serde_json::to_vec(&catalog_json).unwrap()).expect("parse");
    save_catalog_snapshot(&io, &parsed, 1_000, None).expect("save");

    let res = enrich_catalog(
        &io,
        &json!({
            "requests": [{
                "plugin_id": "provider-zenmux",
                "provider_id": "zenmux-builder",
                "default_protocols": ["openai"],
                "models": [
                    {
                        "id": "deepseek/deepseek-v4.1-flash",
                        "capabilities": {"reasoning": false}
                    },
                    {
                        "id": "deepseek/deepseek-v4.2"
                    }
                ]
            }]
        }),
    )
    .expect("enrich");

    assert_eq!(res["has_catalog_misses"], true);
    let models = res["results"][0]["models"].as_array().expect("models");

    let v41 = by_id(models, "deepseek/deepseek-v4.1-flash");
    assert_eq!(
        v41["reasoning_efforts"],
        json!(["none", "low", "high", "max"])
    );
    assert_eq!(v41["supports_reasoning"], true);
    assert_eq!(v41["capabilities"]["reasoning"], true);
    assert_eq!(v41["catalog_source"], "models.dev_family");
    // 继承保守上下文/输出上限与能力，但绝不继承旧模型的价格与发布日期
    assert_eq!(v41["limit"], json!({"context": 131_072, "output": 32_768}));
    assert_eq!(v41["capabilities"]["tool_call"], true);
    assert_eq!(v41["capabilities"]["attachment"], true);
    assert!(v41.get("pricing").is_none());
    assert!(v41.get("release_date").is_none());

    // deepseek-v4.2 没有 canonical deepseek-v4，但同主版本 v4-flash 严格更旧，成功继承 v4 档位
    let v42 = by_id(models, "deepseek/deepseek-v4.2");
    assert_eq!(
        v42["reasoning_efforts"],
        json!(["none", "low", "high", "max"])
    );
    assert_eq!(v42["supports_reasoning"], true);

    // 2. 若 models.dev 仅有跨主版本的 deepseek-v3.2，deepseek-v4.1-flash 不应被 v3.2 降级为 2 档，而由离线矩阵给出 4 档
    let io_v3_only = MemoryIo::default();
    let v3_only = json!({
        "deepseek": {
            "models": {
                "deepseek-v3.2": {
                    "id": "deepseek-v3.2",
                    "limit": {"context": 128000, "output": 8192},
                    "reasoning": true,
                    "reasoning_options": [{"type": "toggle"}]
                }
            }
        }
    });
    let parsed_v3 = parse_models_dev_slice(&serde_json::to_vec(&v3_only).unwrap()).expect("parse");
    save_catalog_snapshot(&io_v3_only, &parsed_v3, 1_000, None).expect("save");

    let res_v3 = enrich_catalog(
        &io_v3_only,
        &json!({
            "plugin_id": "provider-zenmux",
            "provider_id": "zenmux-builder",
            "models": [{"id": "deepseek/deepseek-v4.1-flash"}]
        }),
    )
    .expect("enrich v3 only");
    let m_v3 = &res_v3["results"][0]["models"][0];
    assert_eq!(
        m_v3["reasoning_efforts"],
        json!(["none", "low", "high", "max"])
    );
    assert_eq!(m_v3["catalog_source"], "offline_matrix");
    // 保守 limit 仍可从同家族 v3.2 兜底补齐
    assert_eq!(m_v3["limit"], json!({"context": 128_000, "output": 8_192}));

    // 3. 若 models.dev 已录入 deepseek-v4.1-flash 但仅写 reasoning:true 未写 reasoning_options（Levelless），
    //    仍应由离线矩阵补齐 4 档，同时保持 deepseek-r1 为固定无档位空向量。
    let io_levelless = MemoryIo::default();
    let levelless_json = json!({
        "deepseek": {
            "models": {
                "deepseek-v4.1-flash": { "id": "deepseek-v4.1-flash", "reasoning": true },
                "deepseek-r1": { "id": "deepseek-r1", "reasoning": true }
            }
        }
    });
    let parsed_ll =
        parse_models_dev_slice(&serde_json::to_vec(&levelless_json).unwrap()).expect("parse");
    save_catalog_snapshot(&io_levelless, &parsed_ll, 1_000, None).expect("save");

    let res_ll = enrich_catalog(
        &io_levelless,
        &json!({
            "plugin_id": "provider-zenmux",
            "provider_id": "zenmux-builder",
            "models": [
                {"id": "deepseek/deepseek-v4.1-flash"},
                {"id": "deepseek/deepseek-r1"}
            ]
        }),
    )
    .expect("enrich levelless");
    assert_eq!(res_ll["has_catalog_misses"], false);
    let ll_models = res_ll["results"][0]["models"].as_array().expect("models");
    assert_eq!(
        by_id(ll_models, "deepseek/deepseek-v4.1-flash")["reasoning_efforts"],
        json!(["none", "low", "high", "max"])
    );
    assert_eq!(
        by_id(ll_models, "deepseek/deepseek-r1")["reasoning_efforts"],
        json!([])
    );
    assert_eq!(
        by_id(ll_models, "deepseek/deepseek-r1")["supports_reasoning"],
        true
    );
}

#[test]
fn sibling_inheritance_covers_claude_gpt_future_vendors_and_isolates_namespaces() {
    let io = MemoryIo::default();
    let catalog_json = json!({
        "anthropic": {
            "models": {
                "claude-sonnet-4-6": {
                    "id": "claude-sonnet-4-6",
                    "limit": {"context": 200000, "output": 64000},
                    "modalities": {"input": ["text", "image"], "output": ["text"]},
                    "cost": {"input": 3.0, "output": 15.0},
                    "release_date": "2026-02-01",
                    "tool_call": true,
                    "reasoning": true,
                    "reasoning_options": [
                        {"type": "effort", "values": ["low", "medium", "high", "max"]}
                    ]
                }
            }
        },
        "openai": {
            "models": {
                "gpt-5.4": {
                    "id": "gpt-5.4",
                    "limit": {"context": 400000, "output": 128000},
                    "modalities": {"input": ["text", "image"], "output": ["text"]},
                    "cost": {"input": 2.5, "output": 10.0},
                    "release_date": "2026-03-01",
                    "reasoning": true,
                    "reasoning_options": [
                        {"type": "effort", "values": ["none", "low", "medium", "high", "xhigh"]}
                    ]
                }
            }
        },
        "openrouter": {
            "models": {
                "futurevendor/future-brand-model-2.0": {
                    "id": "futurevendor/future-brand-model-2.0",
                    "limit": {"context": 256000, "output": 32768},
                    "reasoning": true,
                    "reasoning_options": [
                        {"type": "effort", "values": ["low", "medium", "high", "max"]}
                    ]
                },
                "vendor-a/shared-think-1.0": {
                    "id": "vendor-a/shared-think-1.0",
                    "reasoning": true,
                    "reasoning_options": [{"type": "effort", "values": ["low", "high"]}]
                },
                "vendor-b/shared-think-1.0": {
                    "id": "vendor-b/shared-think-1.0",
                    "reasoning": true,
                    "reasoning_options": [
                        {"type": "effort", "values": ["minimal", "low", "medium", "high", "xhigh", "max"]}
                    ]
                }
            }
        },
        "xai": {
            "models": {
                "grok-3-mini": {
                    "id": "grok-3-mini",
                    "reasoning": true,
                    "reasoning_options": [{"type": "effort", "values": ["low", "high"]}]
                }
            }
        }
    });
    let parsed =
        parse_models_dev_slice(&serde_json::to_vec(&catalog_json).unwrap()).expect("parse");
    save_catalog_snapshot(&io, &parsed, 1_000, None).expect("save");

    let res = enrich_catalog(
        &io,
        &json!({
            "requests": [{
                "plugin_id": "provider-zenmux",
                "provider_id": "zenmux-builder",
                "models": [
                    {"id": "anthropic/claude-sonnet-4-7"},
                    {"id": "openai/gpt-5.5"},
                    {"id": "futurevendor/future-brand-model-2.1"},
                    {"id": "futurevendor/future-brand-model-3.0"},
                    {"id": "vendor-a/shared-think-1.1"},
                    {"id": "x-ai/grok-3"}
                ]
            }]
        }),
    )
    .expect("enrich");

    let ms = res["results"][0]["models"].as_array().expect("models");

    let sonnet47 = by_id(ms, "anthropic/claude-sonnet-4-7");
    assert_eq!(
        sonnet47["reasoning_efforts"],
        json!(["low", "medium", "high", "max"])
    );
    assert_eq!(
        sonnet47["limit"],
        json!({"context": 200_000, "output": 64_000})
    );
    assert!(sonnet47.get("pricing").is_none());
    assert!(sonnet47.get("release_date").is_none());

    let gpt55 = by_id(ms, "openai/gpt-5.5");
    assert_eq!(
        gpt55["reasoning_efforts"],
        json!(["none", "low", "medium", "high", "xhigh"])
    );
    assert_eq!(
        gpt55["limit"],
        json!({"context": 400_000, "output": 128_000})
    );
    assert!(gpt55.get("pricing").is_none());

    // 未知新厂商同主版本 & 跨主版本均可前向继承
    let fut21 = by_id(ms, "futurevendor/future-brand-model-2.1");
    assert_eq!(
        fut21["reasoning_efforts"],
        json!(["low", "medium", "high", "max"])
    );
    assert_eq!(
        fut21["limit"],
        json!({"context": 256_000, "output": 32_768})
    );
    let fut30 = by_id(ms, "futurevendor/future-brand-model-3.0");
    assert_eq!(
        fut30["reasoning_efforts"],
        json!(["low", "medium", "high", "max"])
    );

    // 厂商命名空间严格隔离：vendor-a 绝不误继承 vendor-b 的档位
    let va = by_id(ms, "vendor-a/shared-think-1.1");
    assert_eq!(va["reasoning_efforts"], json!(["low", "high"]));

    // 非变体同版本 grok-3 绝不误继承 grok-3-mini
    let grok3 = by_id(ms, "x-ai/grok-3");
    assert_eq!(grok3["reasoning_efforts"], json!([]));
    assert_eq!(grok3["supports_reasoning"], false);
}

#[test]
fn batch_sibling_inheritance_fills_default_effort_and_missing_efforts() {
    let io = MemoryIo::default();
    let res = enrich_catalog(
        &io,
        &json!({
            "plugin_id": "provider-custom",
            "provider_id": "my-custom-gateway",
            "models": [
                {
                    "id": "acme/acme-think-2.0",
                    "reasoning_efforts": ["low", "high", "max"],
                    "default_reasoning_effort": "high",
                    "limit": {"context": 128000, "output": 16384}
                },
                {
                    "id": "acme/acme-think-2.1-flash"
                },
                {
                    "id": "acme/acme-think-2.1-embed"
                }
            ]
        }),
    )
    .expect("enrich");
    let ms = res["results"][0]["models"].as_array().expect("models");
    let v21 = by_id(ms, "acme/acme-think-2.1-flash");
    assert_eq!(v21["reasoning_efforts"], json!(["low", "high", "max"]));
    assert_eq!(v21["default_reasoning_effort"], "high");
    assert_eq!(v21["limit"], json!({"context": 128_000, "output": 16_384}));
    assert_eq!(v21["supports_reasoning"], true);

    // 非对话 embed 变体严格拦截
    let embed = by_id(ms, "acme/acme-think-2.1-embed");
    assert_eq!(embed["reasoning_efforts"], json!([]));
    assert_eq!(embed["supports_reasoning"], false);
}

#[test]
fn safety_guardrails_prevent_false_positives_on_non_chat_and_legacy_models() {
    let io = MemoryIo::default();
    let catalog_json = json!({
        "deepseek": {
            "models": {
                "deepseek-v4": {
                    "id": "deepseek-v4",
                    "reasoning": true,
                    "reasoning_options": [
                        {"type": "effort", "values": ["none", "low", "high", "max"]}
                    ]
                }
            }
        },
        "openai": {
            "models": {
                "gpt-5.4": {
                    "id": "gpt-5.4",
                    "reasoning": true,
                    "reasoning_options": [
                        {"type": "effort", "values": ["none", "low", "medium", "high", "xhigh"]}
                    ]
                }
            }
        },
        "anthropic": {
            "models": {
                "claude-sonnet-4-6": {
                    "id": "claude-sonnet-4-6",
                    "reasoning": true,
                    "reasoning_options": [
                        {"type": "effort", "values": ["low", "medium", "high", "max"]}
                    ]
                }
            }
        }
    });
    let parsed =
        parse_models_dev_slice(&serde_json::to_vec(&catalog_json).unwrap()).expect("parse");
    save_catalog_snapshot(&io, &parsed, 1_000, None).expect("save");

    let blocked = [
        "gpt-3.5-turbo",
        "gpt-3-legacy",
        "gpt-4o",
        "gpt-4.1",
        "claude-3-5-sonnet",
        "deepseek-coder-v1",
        "deepseek-v2",
        "deepseek-v3",
        "deepseek-ocr",
        "deepseek-v4-chat",
        "text-embedding-3-large",
        "bge-reranker-v2",
        "whisper-1",
        "tts-1-hd",
        "dall-e-3",
        "omni-moderation-latest",
        "sora-2",
        "veo-3",
        "gpt-5-audio-preview",
        "qwen3-embedding-8b",
        "qwen3-tts",
        "grok-4-fast-non-reasoning",
    ];
    for id in blocked {
        assert_eq!(
            offline_reasoning_profile(id),
            Some(OfflineReasoningProfile::NonReasoning),
            "expected NonReasoning for {id}"
        );
    }

    let req_models: Vec<Value> = blocked.iter().map(|id| json!({"id": id})).collect();
    let res = enrich_catalog(
        &io,
        &json!({
            "plugin_id": "provider-zenmux",
            "provider_id": "zenmux-builder",
            "models": req_models,
        }),
    )
    .expect("enrich blocked");
    for m in res["results"][0]["models"].as_array().expect("models") {
        assert_eq!(
            m["reasoning_efforts"],
            json!([]),
            "false positive efforts on {}",
            m["id"]
        );
        assert_eq!(
            m["supports_reasoning"], false,
            "false positive supports_reasoning on {}",
            m["id"]
        );
    }

    // 直连供应商显式声明 reasoning:false 时，同家族兄弟启发式绝不强行覆写
    let direct = enrich_catalog(
        &io,
        &json!({
            "plugin_id": "provider-anthropic",
            "provider_id": "anthropic",
            "is_aggregator": false,
            "models": [{
                "id": "claude-sonnet-4-7",
                "capabilities": {"reasoning": false}
            }]
        }),
    )
    .expect("direct");
    let direct_m = &direct["results"][0]["models"][0];
    assert_eq!(direct_m["reasoning_efforts"], json!([]));
    assert_eq!(direct_m["supports_reasoning"], false);
}

#[test]
fn offline_matrix_generalizes_newer_minor_and_major_versions() {
    assert_eq!(
        offline_reasoning_profile("deepseek/deepseek-v4.1-flash"),
        Some(OfflineReasoningProfile::Reasoning(vec![
            "none".into(),
            "low".into(),
            "high".into(),
            "max".into(),
        ]))
    );
    assert_eq!(
        offline_reasoning_profile("deepseek-v5"),
        Some(OfflineReasoningProfile::Reasoning(vec![
            "none".into(),
            "low".into(),
            "high".into(),
            "max".into(),
        ]))
    );
    assert_eq!(
        offline_reasoning_profile("deepseek-v3.3"),
        Some(OfflineReasoningProfile::Reasoning(vec![
            "none".into(),
            "high".into(),
        ]))
    );
    assert_eq!(
        offline_reasoning_profile("glm-4.5v"),
        Some(OfflineReasoningProfile::Reasoning(vec![
            "none".into(),
            "high".into(),
        ]))
    );
    assert_eq!(
        offline_reasoning_profile("gemini-5-pro"),
        Some(OfflineReasoningProfile::Reasoning(vec![
            "low".into(),
            "medium".into(),
            "high".into(),
            "xhigh".into(),
        ]))
    );
    assert_eq!(
        offline_reasoning_profile("qwen5-plus"),
        Some(OfflineReasoningProfile::Reasoning(vec![
            "none".into(),
            "low".into(),
            "high".into(),
            "xhigh".into(),
        ]))
    );
    assert_eq!(
        offline_reasoning_profile("doubao-seed-2.5"),
        Some(OfflineReasoningProfile::Reasoning(vec![
            "minimal".into(),
            "low".into(),
            "medium".into(),
            "high".into(),
        ]))
    );
    assert_eq!(
        offline_reasoning_profile("grok-4.1"),
        Some(OfflineReasoningProfile::Reasoning(vec![
            "low".into(),
            "medium".into(),
            "high".into(),
        ]))
    );
    assert_eq!(
        offline_reasoning_profile("step-4"),
        Some(OfflineReasoningProfile::Reasoning(vec![
            "low".into(),
            "medium".into(),
            "high".into(),
        ]))
    );
}

#[test]
fn catalog_miss_signal_ignores_exact_hits_and_non_chat_noise() {
    let io = MemoryIo::default();
    let catalog_json = json!({
        "openai": {
            "models": {
                "gpt-5.4": {
                    "id": "gpt-5.4",
                    "reasoning": true,
                    "reasoning_options": [
                        {"type": "effort", "values": ["none", "low", "medium", "high", "xhigh"]}
                    ]
                }
            }
        }
    });
    let parsed =
        parse_models_dev_slice(&serde_json::to_vec(&catalog_json).unwrap()).expect("parse");
    save_catalog_snapshot(&io, &parsed, 1_000, None).expect("save");

    // 全部有效对话模型均精确命中，噪声模型（embedding / media / legacy / ft:）未命中也不触发 miss
    let clean = enrich_catalog(
        &io,
        &json!({
            "plugin_id": "provider-zenmux",
            "provider_id": "zenmux-builder",
            "models": [
                {"id": "openai/gpt-5.4"},
                {"id": "text-embedding-3-large", "protocols": ["embeddings"]},
                {"id": "google/imagen-3", "protocols": ["images"]},
                {"id": "gpt-3-legacy"},
                {"id": "ft:gpt-4o:my-org"}
            ]
        }),
    )
    .expect("clean");
    assert_eq!(clean["has_catalog_misses"], false);

    // 出现尚未录入的新对话模型（即便同族启发式给出档位），仍上报 has_catalog_misses: true
    let missed = enrich_catalog(
        &io,
        &json!({
            "plugin_id": "provider-zenmux",
            "provider_id": "zenmux-builder",
            "models": [
                {"id": "openai/gpt-5.4"},
                {"id": "deepseek/deepseek-v4.1-flash"}
            ]
        }),
    )
    .expect("missed");
    assert_eq!(missed["has_catalog_misses"], true);
}

#[test]
fn smart_freshness_ttl_304_cooldown_and_manual_ui_click() {
    assert_eq!(DEFAULT_TTL_SECS, 3600);
    assert_eq!(FORCE_MIN_INTERVAL_SECS, 300);

    let io = MemoryIo::default();
    let default_settings = json!({});
    let catalog = parse_models_dev_slice(
        br#"{"openai":{"models":{"gpt-5.4":{"id":"gpt-5.4","reasoning":true,"reasoning_options":[{"type":"effort","values":["low","high"]}]}}}}"#,
    )
    .expect("parse");

    io.set_http(Ok(HttpStreamOutcome::Catalog {
        etag: Some("\"e1\"".into()),
        date_secs: Some(10_000),
        catalog,
    }));
    let r1 = refresh_catalog(
        &io,
        &json!({"force": false, "now_unix_secs": 10_000}),
        &default_settings,
    )
    .expect("seed");
    assert_eq!(r1["refreshed"], true);
    assert_eq!(r1["not_modified"], false);

    // 1 小时 TTL 内 force=false 跳过
    let r_within = refresh_catalog(
        &io,
        &json!({"force": false, "now_unix_secs": 13_599}),
        &default_settings,
    )
    .expect("within ttl");
    assert_eq!(r_within["skipped"], true);
    assert_eq!(r_within["refreshed"], false);

    // 满 1 小时后发出条件请求；304 推进 fetched_at 但返回 refreshed: false
    io.set_http(Ok(HttpStreamOutcome::NotModified {
        etag: Some("\"e1\"".into()),
        date_secs: None,
    }));
    let r_304 = refresh_catalog(
        &io,
        &json!({"force": false, "now_unix_secs": 13_600}),
        &default_settings,
    )
    .expect("304");
    assert_eq!(r_304["refreshed"], false);
    assert_eq!(r_304["not_modified"], true);
    assert_eq!(r_304["skipped"], false);
    assert_eq!(r_304["fetched_at"], 13_600);

    // 304 后进入下一个 1 小时窗口，再次自动检查跳过
    let r_next = refresh_catalog(
        &io,
        &json!({"force": false, "now_unix_secs": 15_000}),
        &default_settings,
    )
    .expect("skip after 304");
    assert_eq!(r_next["skipped"], true);

    // 失败后 5 分钟冷却期内不再撞击上游
    io.set_http(Err(PluginError::internal("upstream 503")));
    assert!(
        refresh_catalog(
            &io,
            &json!({"force": true, "now_unix_secs": 15_000}),
            &default_settings,
        )
        .is_err()
    );
    let r_cool = refresh_catalog(
        &io,
        &json!({"force": true, "now_unix_secs": 15_120}),
        &default_settings,
    )
    .expect("cooldown skip");
    assert_eq!(r_cool["skipped"], true);
    assert_eq!(r_cool["refreshed"], false);

    // 声明式 UI 按钮触发（无 force/now_unix_secs）视为用户手动立即同步
    io.set_http(Ok(HttpStreamOutcome::NotModified {
        etag: Some("\"e2\"".into()),
        date_secs: Some(15_130),
    }));
    let r_manual = refresh_catalog(&io, &json!({}), &default_settings).expect("manual ui click");
    assert_eq!(r_manual["skipped"], false);
    assert_eq!(r_manual["not_modified"], true);
    assert_eq!(r_manual["refreshed"], false);
    assert_eq!(r_manual["etag"], "\"e2\"");
    let st = catalog_status(&io, &json!({"now_unix_secs": 15_200}), &default_settings);
    assert_eq!(st["source_status"], "ready");
    assert_eq!(st["last_error"], Value::Null);
}

#[test]
fn disabled_siblings_and_thinking_variants_never_bleed_reasoning_to_non_reasoning_models() {
    // 1. base_family_from_kin 不剥离 `-thinking` / `-reasoning`，确保 opt-in 思考变体仅限 Tier 1 同族继承
    assert_eq!(base_family_from_kin("solar-pro-reasoning"), None);
    assert_eq!(base_family_from_kin("acme-model-thinking"), None);

    let io = MemoryIo::default();
    let catalog_json = json!({
        "xai": {
            "models": {
                "grok-3": {
                    "id": "grok-3",
                    "reasoning": false
                },
                "grok-3-mini": {
                    "id": "grok-3-mini",
                    "reasoning": true,
                    "reasoning_options": [{"type": "effort", "values": ["low", "high"]}]
                }
            }
        },
        "upstage": {
            "models": {
                "solar-pro-2": {
                    "id": "solar-pro-2",
                    "reasoning": false
                },
                "solar-pro-2-reasoning": {
                    "id": "solar-pro-2-reasoning",
                    "reasoning": true,
                    "reasoning_options": [{"type": "effort", "values": ["low", "medium", "high"]}]
                }
            }
        },
        "openrouter": {
            "models": {
                "acme/foo-2.0": {
                    "id": "acme/foo-2.0",
                    "reasoning": true,
                    "reasoning_options": [{"type": "effort", "values": ["low", "high"]}]
                },
                "acme/foo-2.1": {
                    "id": "acme/foo-2.1",
                    "reasoning": false
                }
            }
        }
    });
    let parsed =
        parse_models_dev_slice(&serde_json::to_vec(&catalog_json).unwrap()).expect("parse");
    save_catalog_snapshot(&io, &parsed, 1_000, None).expect("save");

    let res = enrich_catalog(
        &io,
        &json!({
            "requests": [
                {
                    "plugin_id": "provider-zenmux",
                    "provider_id": "zenmux-builder",
                    "models": [
                        {"id": "x-ai/grok-3.1"},
                        {"id": "upstage/solar-pro-2.1"},
                        {"id": "upstage/solar-pro-2.1-reasoning"},
                        {"id": "acme/foo-2.0"},
                        {"id": "acme/foo-2.2"}
                    ]
                },
                {
                    "plugin_id": "provider-custom",
                    "provider_id": "direct-acme",
                    "is_aggregator": false,
                    "models": [
                        {
                            "id": "batchvendor/bar-2.0",
                            "reasoning_efforts": ["low", "high"]
                        },
                        {
                            "id": "batchvendor/bar-2.1",
                            "capabilities": {"reasoning": false}
                        },
                        {
                            "id": "batchvendor/bar-2.2"
                        }
                    ]
                }
            ]
        }),
    )
    .expect("enrich");

    let zm = res["results"][0]["models"].as_array().expect("zm");
    // grok-3 (Disabled, Tier 1) 阻断向 grok-3-mini (Tier 2) 回退
    let grok31 = by_id(zm, "x-ai/grok-3.1");
    assert_eq!(grok31["reasoning_efforts"], json!([]));
    assert_eq!(grok31["supports_reasoning"], false);

    // solar-pro-2.1 绝不从 solar-pro-2-reasoning 继承思考档位
    let solar21 = by_id(zm, "upstage/solar-pro-2.1");
    assert_eq!(solar21["reasoning_efforts"], json!([]));
    assert_eq!(solar21["supports_reasoning"], false);

    // 但同为 `-reasoning` 变体的 solar-pro-2.1-reasoning 仍可经 Tier 1 精确同族继承
    let solar21r = by_id(zm, "upstage/solar-pro-2.1-reasoning");
    assert_eq!(
        solar21r["reasoning_efforts"],
        json!(["low", "medium", "high"])
    );
    assert_eq!(solar21r["supports_reasoning"], true);

    // acme/foo-2.2 遇到较新的 acme/foo-2.1 (Disabled)，绝不退回 acme/foo-2.0（也不被同批次 foo-2.0 覆盖）
    let foo22 = by_id(zm, "acme/foo-2.2");
    assert_eq!(foo22["reasoning_efforts"], json!([]));
    assert_eq!(foo22["supports_reasoning"], false);

    // 同批次直连供应商中，bar-2.1 显式禁用推理，阻断 bar-2.2 从更老的 bar-2.0 继承
    let direct = res["results"][1]["models"].as_array().expect("direct");
    let bar22 = by_id(direct, "batchvendor/bar-2.2");
    assert_eq!(bar22["reasoning_efforts"], json!([]));
    assert_eq!(bar22["supports_reasoning"], false);
}

#[test]
fn cold_empty_failure_enforces_five_minute_cooldown() {
    let io = MemoryIo::default();
    let settings = json!({});

    // 冷启动空缓存首次拉取失败，记录 last_attempt_at = 20_000
    io.set_http(Err(PluginError::internal("offline timeout")));
    assert!(
        refresh_catalog(
            &io,
            &json!({"force": false, "now_unix_secs": 20_000}),
            &settings,
        )
        .is_err()
    );

    // 25 秒后 miss 驱动触发 force=true，因仍在 5 分钟冷却窗口内应跳过，避免单次 refresh_models 撞墙两次
    let r_miss_retry = refresh_catalog(
        &io,
        &json!({"force": true, "now_unix_secs": 20_025}),
        &settings,
    )
    .expect("cold cooldown skip");
    assert_eq!(r_miss_retry["skipped"], true);
    assert_eq!(r_miss_retry["refreshed"], false);

    // 满 5 分钟（300 秒）后恢复自动重试并成功填充
    let catalog = parse_models_dev_slice(
        br#"{"openai":{"models":{"gpt-5.4":{"id":"gpt-5.4","reasoning":true,"reasoning_options":[{"type":"effort","values":["low","high"]}]}}}}"#,
    )
    .expect("parse");
    io.set_http(Ok(HttpStreamOutcome::Catalog {
        etag: Some("\"cold-1\"".into()),
        date_secs: Some(20_300),
        catalog,
    }));
    let r_recover = refresh_catalog(
        &io,
        &json!({"force": false, "now_unix_secs": 20_300}),
        &settings,
    )
    .expect("recover after cooldown");
    assert_eq!(r_recover["skipped"], false);
    assert_eq!(r_recover["refreshed"], true);
    assert_eq!(r_recover["model_count"], 1);
}
