use serde_json::{Value, json};

use crate::{
    BREAKER_THRESHOLD, State, candidate_key, describe, is_chat_protocol,
    is_passthrough_only_protocol, normalize_protocol, record, select, select_with_env,
};

use super::{MockEnv, decision_settings, providers, settings};

// -------------------------------------------------------- 静态路由回归单测

#[test]
fn failover_protocol_filter_and_default_route() {
    let mut st = State::default();
    let out = select(
        &settings(),
        &mut st,
        &json!({"op": "route", "model": "smart", "protocol": "openai"}),
    );
    assert_eq!(providers(&out), ["a", "b"]);
    assert_eq!(out["candidates"][0]["pool"], "a", "缺省池名等于 provider");
    assert_eq!(out["candidates"][0]["target"], "provider");
    assert_eq!(out["decision"], Value::Null);
    let out = select(
        &settings(),
        &mut st,
        &json!({"op": "route", "model": "smart", "protocol": "anthropic"}),
    );
    assert_eq!(providers(&out), ["c"]);
    let out = select(
        &settings(),
        &mut st,
        &json!({"op": "route", "model": "unknown", "protocol": "openai"}),
    );
    assert_eq!(providers(&out), ["a", "b"], "未知别名走默认路由");
    assert_eq!(
        select(&json!({}), &mut st, &json!({"model": "x"})),
        json!({"candidates": [], "decision": null})
    );

    // exact_only skips default_route fallback while still matching {provider}/{model},
    // and default_only evaluates only default_route.
    let no_default = select(
        &settings(),
        &mut st,
        &json!({"op": "route", "model": "unknown", "protocol": "openai", "exact_only": true}),
    );
    assert_eq!(providers(&no_default), Vec::<String>::new());

    let qual = select(
        &settings(),
        &mut st,
        &json!({"op": "route", "model": "b/m2", "protocol": "openai", "exact_only": true}),
    );
    assert_eq!(providers(&qual), ["b"]);

    let def_only = select(
        &settings(),
        &mut st,
        &json!({"op": "route", "model": "rr", "protocol": "openai", "default_only": true}),
    );
    assert_eq!(providers(&def_only), ["a", "b"]);
}

#[test]
fn round_robin_rotates_and_breaker_demotes() {
    let mut st = State::default();
    let ctx = json!({"op": "route", "model": "rr"});
    assert_eq!(providers(&select(&settings(), &mut st, &ctx)), ["a", "b"]);
    assert_eq!(providers(&select(&settings(), &mut st, &ctx)), ["b", "a"]);
    let ctx = json!({"op": "route", "model": "smart"});
    for _ in 0..BREAKER_THRESHOLD {
        record(
            &mut st,
            &json!({"plugin": "p", "provider": "a", "model": "m1", "ok": false}),
        );
    }
    assert_eq!(
        providers(&select(&settings(), &mut st, &ctx)),
        ["b", "a"],
        "熔断后降到队尾"
    );
    record(
        &mut st,
        &json!({"plugin": "p", "provider": "a", "model": "m1", "ok": true}),
    );
    assert_eq!(
        providers(&select(&settings(), &mut st, &ctx)),
        ["a", "b"],
        "成功一次即恢复"
    );
    let back = State::from_json(&st.to_json());
    assert_eq!(back, st);
}

#[test]
fn list_models_and_random_is_permutation() {
    let mut st = State::default();
    let models = select(&settings(), &mut st, &json!({"op": "list-models"}));
    assert_eq!(
        models,
        json!([
            {"id": "smart", "protocols": ["openai", "anthropic"]},
            {"id": "rr", "protocols": ["openai"]}
        ])
    );
    let s = json!({"routes": [{"name": "r", "strategy": "random", "candidates": [
        {"provider": "a"}, {"provider": "b"}, {"provider": "c"}]}]});
    let mut seen = std::collections::BTreeSet::new();
    for _ in 0..12 {
        let mut p = providers(&select(&s, &mut st, &json!({"model": "r"})));
        seen.insert(p.join(""));
        p.sort();
        assert_eq!(p, ["a", "b", "c"]);
    }
    assert!(seen.len() > 1, "random 应当产生不同顺序");
    assert!(describe(&settings())["nodes"].is_array());
}

fn federated() -> Value {
    json!({
        "routes": [
            {"name": "code-model", "candidates": [
                {"target": "peer", "peer_id": "corp-gpu", "model": "corp-code"},
                {"target": "peer", "peer_id": "cloud-hk", "model": "cloud-code"},
                {"plugin": "provider-std", "provider": "openai", "model": "gpt-4o"}
            ]},
            {"name": "fast-chat", "allow_cross_zone_fallback": true, "candidates": [
                {"target": "peer", "peer_id": "home-gpu", "model": "qwen"},
                {"target": "peer", "peer_id": "cloud-hk", "model": "deepseek", "allow_cross_zone_fallback": false}
            ]},
            {"name": "legacy", "candidates": [
                {"plugin": "peer", "provider": "corp-gpu", "model": "corp-code"}
            ]}
        ],
        "aliases": {
            "claude-sonnet-4-5": "cloud-hk/claude-sonnet-4-5",
            "coder": "code-model"
        }
    })
}

#[test]
fn peer_candidates_pass_through_target_and_zone_switch() {
    let mut st = State::default();
    let out = select(
        &federated(),
        &mut st,
        &json!({"op": "route", "model": "code-model", "protocol": "anthropic"}),
    );
    assert_eq!(providers(&out), ["corp-gpu", "cloud-hk"]);
    assert_eq!(out["candidates"][0]["target"], "peer");
    assert_eq!(out["candidates"][0]["model"], "corp-code");
    assert_eq!(out["candidates"][1]["allow_cross_zone_fallback"], false);
    assert!(out["candidates"][0].get("plugin").is_none());

    let out = select(
        &federated(),
        &mut st,
        &json!({"op": "route", "model": "fast-chat"}),
    );
    assert_eq!(out["candidates"][0]["allow_cross_zone_fallback"], true);
    assert_eq!(out["candidates"][1]["allow_cross_zone_fallback"], false);

    let out = select(
        &federated(),
        &mut st,
        &json!({"op": "route", "model": "legacy"}),
    );
    assert_eq!(out["candidates"][0]["target"], "peer");
    assert_eq!(out["candidates"][0]["peer_id"], "corp-gpu");
}

#[test]
fn aliases_bind_logical_names_to_peer_models_and_routes() {
    let mut st = State::default();
    let out = select(
        &federated(),
        &mut st,
        &json!({"op": "route", "model": "claude-sonnet-4-5", "protocol": "anthropic"}),
    );
    assert_eq!(
        out,
        json!({
            "candidates": [{"target": "peer", "peer_id": "cloud-hk", "model": "claude-sonnet-4-5", "allow_cross_zone_fallback": false}],
            "decision": null
        })
    );
    let out = select(
        &federated(),
        &mut st,
        &json!({"op": "route", "model": "coder"}),
    );
    assert_eq!(providers(&out), ["corp-gpu", "cloud-hk", "openai"]);
    let models = select(&federated(), &mut st, &json!({"op": "list-models"}));
    let ids: Vec<&str> = models
        .as_array()
        .expect("arr")
        .iter()
        .filter_map(|m| m["id"].as_str())
        .collect();
    assert_eq!(
        ids,
        [
            "code-model",
            "fast-chat",
            "legacy",
            "claude-sonnet-4-5",
            "coder"
        ]
    );
}

#[test]
fn peer_breaker_keys_by_peer_and_model() {
    let mut st = State::default();
    for _ in 0..BREAKER_THRESHOLD {
        record(
            &mut st,
            &json!({"target": "peer", "peer_id": "corp-gpu", "model": "corp-code", "ok": false}),
        );
    }
    let out = select(
        &federated(),
        &mut st,
        &json!({"op": "route", "model": "code-model"}),
    );
    assert_eq!(providers(&out), ["cloud-hk", "openai", "corp-gpu"]);
    assert_eq!(
        candidate_key(&json!({"plugin": "peer", "provider": "corp-gpu", "model": "corp-code"})),
        "peer:corp-gpu/corp-code"
    );
    let d = describe(&federated());
    let text = d.to_string();
    assert!(text.contains("远程服务器 corp-gpu/corp-code"));
    assert!(text.contains("模型别名"));
}

#[test]
fn gemini_protocol_and_multi_protocol_candidates() {
    let cfg = json!({
        "routes": [
            {"name": "gemini-pro", "strategy": "failover", "candidates": [
                {"plugin": "provider-zenmux", "provider": "zenmux-builder", "model": "google/gemini-2.5-pro", "protocols": ["Gemini", "openai"]},
                {"plugin": "provider-std", "provider": "gemini", "model": "gemini-2.5-pro", "protocol": "gemini"},
                {"plugin": "provider-std", "provider": "openai", "model": "gpt-4o"}
            ]},
            {"name": "gemini-image", "candidates": [
                {"plugin": "provider-zenmux", "provider": "zenmux-payg", "model": "google/gemini-3-pro-image", "protocol": "gemini"}
            ]}
        ],
        "aliases": {
            "google/gemini-2.5-pro": "gemini-pro",
            "remote-gemini": "corp-gpu/gemini-2.5-pro"
        }
    });
    let mut st = State::default();
    let out = select(
        &cfg,
        &mut st,
        &json!({"op": "route", "model": "gemini-pro", "protocol": "gemini"}),
    );
    assert_eq!(providers(&out), ["zenmux-builder", "gemini"]);
    assert_eq!(out["candidates"][0]["model"], "google/gemini-2.5-pro");
    assert_eq!(out["candidates"][1]["model"], "gemini-2.5-pro");

    let oa = select(
        &cfg,
        &mut st,
        &json!({"op": "route", "model": "gemini-pro", "protocol": "openai"}),
    );
    assert_eq!(providers(&oa), ["zenmux-builder", "openai"]);

    let an = select(
        &cfg,
        &mut st,
        &json!({"op": "route", "model": "gemini-image", "protocol": "openai"}),
    );
    assert_eq!(
        an,
        json!({"candidates": [], "decision": null}),
        "仅支持 gemini 的路由不匹配 openai 请求"
    );

    // 熔断降级与恢复（带斜杠的 ZenMux 模型名）
    for _ in 0..BREAKER_THRESHOLD {
        record(
            &mut st,
            &json!({
                "target": "provider",
                "plugin": "provider-zenmux",
                "provider": "zenmux-builder",
                "model": "google/gemini-2.5-pro",
                "ok": false
            }),
        );
    }
    let demoted = select(
        &cfg,
        &mut st,
        &json!({"op": "route", "model": "google/gemini-2.5-pro", "protocol": "gemini"}),
    );
    assert_eq!(providers(&demoted), ["gemini", "zenmux-builder"]);

    // list-models 上报每个路由组与别名支持的协议
    let models = select(&cfg, &mut st, &json!({"op": "list-models"}));
    assert_eq!(
        models,
        json!([
            {"id": "gemini-pro", "protocols": ["openai", "gemini"]},
            {"id": "gemini-image", "protocols": ["gemini"]},
            {"id": "google/gemini-2.5-pro", "protocols": ["openai", "gemini"]},
            {"id": "remote-gemini", "protocols": ["openai", "anthropic", "gemini"]}
        ])
    );

    let desc = describe(&cfg).to_string();
    assert!(desc.contains("[gemini, openai]"), "{desc}");
    assert!(desc.contains("[gemini]"), "{desc}");
}

#[test]
fn two_tier_cross_protocol_routing_and_opt_out_switch() {
    let cfg = json!({
        "routes": [
            {"name": "hybrid", "strategy": "failover", "auto_discovered": true, "candidates": [
                {"plugin": "provider-std", "provider": "anthropic", "model": "claude-sonnet-4-5", "protocol": "anthropic"},
                {"plugin": "provider-std", "provider": "openai", "model": "gpt-4o", "protocol": "openai_chat"},
                {"plugin": "provider-std", "provider": "gemini", "model": "gemini-2.5-pro", "protocol": "gemini"}
            ]},
            {"name": "manual-priority", "strategy": "failover", "candidates": [
                {"target": "peer", "peer_id": "vm-us-0-5", "model": "gpt-6.3-astra", "protocol": "openai_responses"},
                {"plugin": "provider-std", "provider": "openai", "model": "gpt-4o", "protocol": "openai_chat"},
                {"plugin": "provider-std", "provider": "gemini", "model": "gemini-2.5-pro", "protocol": "gemini"}
            ]},
            {"name": "strict-anthropic", "allow_protocol_translation": false, "candidates": [
                {"plugin": "provider-std", "provider": "anthropic", "model": "claude-sonnet-4-5", "protocol": "anthropic"}
            ]},
            {"name": "per-cand-opt-out", "candidates": [
                {"plugin": "provider-std", "provider": "anthropic", "model": "claude-private", "protocol": "anthropic", "allow_protocol_translation": false},
                {"plugin": "provider-std", "provider": "gemini", "model": "gemini-2.5-pro", "protocol": "gemini"}
            ]},
            {"name": "multi-proto", "candidates": [
                {"plugin": "provider-zenmux", "provider": "zm", "model": "m", "protocols": ["gemini", "anthropic"]}
            ]}
        ]
    });
    let mut st = State::default();

    // 自动合并路由（auto_discovered = true）：Tier 1（同协议 openai_chat）排在 Tier 2（anthropic/gemini）之前
    let out = select(
        &cfg,
        &mut st,
        &json!({
            "op": "route",
            "model": "hybrid",
            "protocol": "openai",
            "canonical_protocol": "openai_chat",
            "translatable_protocols": ["anthropic", "gemini"]
        }),
    );
    assert_eq!(providers(&out), ["openai", "anthropic", "gemini"]);
    assert_eq!(out["candidates"][0]["protocol"], "openai_chat");
    assert_eq!(out["candidates"][1]["protocol"], "anthropic");
    assert_eq!(out["candidates"][2]["protocol"], "gemini");

    // 用户手动排列的 failover 自定义路线：严格尊重 #1 -> #2 -> #3 顺序，即使 #1 需要跨协议转换也不降档
    let manual = select(
        &cfg,
        &mut st,
        &json!({
            "op": "route",
            "model": "manual-priority",
            "protocol": "openai",
            "canonical_protocol": "openai_chat",
            "translatable_protocols": ["openai_responses", "anthropic", "gemini"]
        }),
    );
    assert_eq!(providers(&manual), ["vm-us-0-5", "openai", "gemini"]);
    assert_eq!(manual["candidates"][0]["target"], "peer");
    assert_eq!(manual["candidates"][0]["protocol"], "openai_responses");
    assert_eq!(manual["candidates"][1]["protocol"], "openai_chat");
    assert_eq!(manual["candidates"][2]["protocol"], "gemini");

    // 无 translatable_protocols 时严格退化为同协议过滤（兼容无 protocol 插件的旧网关）
    let no_tx = select(
        &cfg,
        &mut st,
        &json!({"op": "route", "model": "hybrid", "protocol": "openai"}),
    );
    assert_eq!(providers(&no_tx), ["openai"]);

    // 路由级 allow_protocol_translation = false 禁止异协议候选
    let blocked = select(
        &cfg,
        &mut st,
        &json!({
            "op": "route",
            "model": "strict-anthropic",
            "canonical_protocol": "openai_chat",
            "translatable_protocols": ["anthropic"]
        }),
    );
    assert_eq!(blocked, json!({"candidates": [], "decision": null}));

    // 候选级 allow_protocol_translation = false 跳过该候选但允许其余可转换候选
    let partial = select(
        &cfg,
        &mut st,
        &json!({
            "op": "route",
            "model": "per-cand-opt-out",
            "canonical_protocol": "openai_chat",
            "translatable_protocols": ["anthropic", "gemini"]
        }),
    );
    assert_eq!(providers(&partial), ["gemini"]);
    assert_eq!(partial["candidates"][0]["protocol"], "gemini");

    // 多协议候选按 translatable_protocols 偏好顺序选取目标协议
    let pref = select(
        &cfg,
        &mut st,
        &json!({
            "op": "route",
            "model": "multi-proto",
            "canonical_protocol": "openai_responses",
            "translatable_protocols": ["anthropic", "gemini"]
        }),
    );
    assert_eq!(providers(&pref), ["zm"]);
    assert_eq!(pref["candidates"][0]["protocol"], "anthropic");

    // list-models 透传 allow_protocol_translation = false
    let models = select(&cfg, &mut st, &json!({"op": "list-models"}));
    let strict_entry = models
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == "strict-anthropic")
        .unwrap();
    assert_eq!(strict_entry["allow_protocol_translation"], false);
}

#[test]
fn describe_includes_decision_and_affinity_columns() {
    let cfg = decision_settings("systemone", 10_000);
    let d = describe(&cfg);
    let ui: zenpie_decl::PluginUiDescribe =
        serde_json::from_value(d.clone()).expect("zenpie-decl 1.1 envelope");
    zenpie_decl::validate_status_view(ui.status.as_ref().expect("status")).expect("valid status");
    assert_eq!(d["layout"], "form_settings");
    let table = &d["nodes"][0]["children"][0];
    assert_eq!(
        table["columns"],
        json!([
            "模型别名",
            "分配方式",
            "备用顺序",
            "切换到远程服务器备用",
            "智能选路",
            "连续对话保持"
        ])
    );
    let rows = table["rows"].as_array().expect("rows");
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0][4], "Jev · jev-latest（≤800ms）");
    assert_eq!(rows[0][5], "滑动 3600s");
    assert_eq!(rows[1][4], "未开启");
    assert_eq!(rows[1][5], "—");
}

// -------------------------------------------------------- 非对话透传协议不变量单测（§2.1 & §5.2）

#[test]
fn normalizes_all_passthrough_and_chat_protocol_aliases() {
    for (raw, expected) in [
        ("openai", "openai_chat"),
        (" chat ", "openai_chat"),
        ("OpenAI-Chat", "openai_chat"),
        ("responses", "openai_responses"),
        ("OpenAI_Responses", "openai_responses"),
        ("anthropic", "anthropic"),
        (" CLAUDE ", "anthropic"),
        ("gemini", "gemini"),
        ("Google", "gemini"),
        ("embeddings", "embeddings"),
        (" EMBEDDING ", "embeddings"),
        ("openai_embeddings", "embeddings"),
        ("OpenAI-Embeddings", "embeddings"),
        ("rerank", "rerank"),
        (" Reranking ", "rerank"),
        ("openai_rerank", "rerank"),
        ("Cohere_Rerank", "rerank"),
        ("systemone", "systemone"),
        (" system_one ", "systemone"),
        ("System-One", "systemone"),
        ("decisions", "systemone"),
        ("DECISION", "systemone"),
        ("jev", "systemone"),
        ("images", "images"),
        ("image", "images"),
        ("openai_images", "images"),
        ("images/generations", "images"),
        ("images/edits", "images"),
        ("videos", "videos"),
        ("video", "videos"),
        ("openai_videos", "videos"),
    ] {
        assert_eq!(normalize_protocol(raw), expected, "alias `{raw}`");
    }

    for p in [
        "embeddings",
        "embedding",
        "rerank",
        "cohere_rerank",
        "systemone",
        "jev",
        "images",
        "image",
        "videos",
        "video",
    ] {
        assert!(is_passthrough_only_protocol(p), "{p}");
        assert!(!is_chat_protocol(p), "{p}");
    }
    for p in ["openai", "chat", "responses", "claude", "google"] {
        assert!(is_chat_protocol(p), "{p}");
        assert!(!is_passthrough_only_protocol(p), "{p}");
    }
}

#[test]
fn passthrough_protocols_enforce_tier1_isolation_and_default_route_anti_crosstalk() {
    let cfg = json!({
        "routes": [
            {
                "name": "chat-default",
                "allow_protocol_translation": true,
                "candidates": [
                    {"plugin": "provider-std", "provider": "openai", "model": "gpt-4o"},
                    {"plugin": "provider-std", "provider": "anthropic", "model": "claude-sonnet-4-5", "protocol": "anthropic"}
                ]
            },
            {
                "name": "mixed-embed",
                "allow_protocol_translation": true,
                "candidates": [
                    {"plugin": "provider-std", "provider": "openai", "model": "gpt-4o", "protocol": "openai_chat"},
                    {"plugin": "provider-zenmux", "provider": "zenmux-payg", "model": "openai/text-embedding-3-large", "protocol": "openai-embeddings"},
                    {"target": "peer", "peer_id": "lan-gpu", "model": "bge-m3"}
                ]
            },
            {
                "name": "pure-rerank",
                "allow_protocol_translation": true,
                "candidates": [
                    {"plugin": "provider-zenmux", "provider": "zenmux-payg", "model": "baai/bge-reranker-v2-m3", "protocol": "cohere_rerank"}
                ]
            },
            {
                "name": "pure-systemone",
                "allow_protocol_translation": true,
                "candidates": [
                    {"plugin": "provider-zenmux", "provider": "zenmux-payg", "model": "typesafe/jev-1", "protocols": ["decisions"]}
                ]
            }
        ],
        "default_route": "chat-default"
    });
    let mut st = State::default();

    // 1. 未知模型回退到聊天 default_route（含无标签默认 openai_chat 候选）时，三类透传协议绝不误命中
    for proto in ["embeddings", "rerank", "systemone"] {
        let missed = select(
            &cfg,
            &mut st,
            &json!({
                "op": "route",
                "model": "unregistered-model",
                "protocol": proto,
                "canonical_protocol": proto,
                "translatable_protocols": ["openai_chat", "anthropic", "gemini", "openai_responses"]
            }),
        );
        assert_eq!(
            missed,
            json!({"candidates": [], "decision": null}),
            "default_route 绝不可串台接管 {proto}"
        );
    }

    // 2. 混合路由组对 embeddings 请求仅返回同协议 Tier-1 候选与未限协议 Peer，忽略 openai_chat 候选与 translatable_protocols
    let embed_out = select(
        &cfg,
        &mut st,
        &json!({
            "op": "route",
            "model": "mixed-embed",
            "protocol": "embedding",
            "translatable_protocols": ["openai_chat", "anthropic"]
        }),
    );
    assert_eq!(providers(&embed_out), ["zenmux-payg", "lan-gpu"]);
    assert_eq!(embed_out["candidates"][0]["protocol"], "embeddings");
    assert_eq!(
        embed_out["candidates"][0]["allow_protocol_translation"],
        false
    );
    assert_eq!(embed_out["candidates"][1]["target"], "peer");
    assert_eq!(
        embed_out["candidates"][1]["allow_protocol_translation"],
        false
    );

    // 3. 兼容别名匹配 rerank / systemone 纯透传路由
    let rerank_out = select(
        &cfg,
        &mut st,
        &json!({"op": "route", "model": "pure-rerank", "protocol": "reranking"}),
    );
    assert_eq!(providers(&rerank_out), ["zenmux-payg"]);
    assert_eq!(rerank_out["candidates"][0]["protocol"], "rerank");
    assert_eq!(
        rerank_out["candidates"][0]["allow_protocol_translation"],
        false
    );

    let sys1_out = select(
        &cfg,
        &mut st,
        &json!({"op": "route", "model": "pure-systemone", "protocol": "jev"}),
    );
    assert_eq!(providers(&sys1_out), ["zenmux-payg"]);
    assert_eq!(sys1_out["candidates"][0]["protocol"], "systemone");
    assert_eq!(
        sys1_out["candidates"][0]["allow_protocol_translation"],
        false
    );

    // 4. 反向隔离：向纯透传路由发送对话请求（即使 translatable_protocols 误传了透传协议名）也绝不命中 Tier-2
    for pure_route in ["pure-rerank", "pure-systemone"] {
        let chat_to_pass = select(
            &cfg,
            &mut st,
            &json!({
                "op": "route",
                "model": pure_route,
                "protocol": "openai_chat",
                "translatable_protocols": ["anthropic", "rerank", "systemone", "embeddings"]
            }),
        );
        assert_eq!(
            chat_to_pass,
            json!({"candidates": [], "decision": null}),
            "对话请求绝不可跨协议命中 {pure_route}"
        );
    }

    // 5. list-models 对纯透传路由强制标记 allow_protocol_translation = false
    let listed = select(&cfg, &mut st, &json!({"op": "list-models"}));
    let arr = listed.as_array().expect("list-models array");
    let by_id = |id: &str| arr.iter().find(|m| m["id"] == id).expect(id);
    assert_eq!(by_id("pure-rerank")["allow_protocol_translation"], false);
    assert_eq!(by_id("pure-systemone")["allow_protocol_translation"], false);
}

#[test]
fn passthrough_protocols_skip_external_decision_and_never_request_prompt_digest() {
    let cfg = json!({
        "routes": [
            {
                "name": "passthrough-group",
                "strategy": "round_robin",
                "decision": {
                    "enabled": true,
                    "kind": "systemone",
                    "base_url": "https://zenmux.ai/api/v1",
                    "model": "typesafe/jev-1",
                    "pool": "zenmux-payg",
                    "timeout_ms": 800,
                    "min_confidence": 0.6
                },
                "candidates": [
                    {"id": "c1", "plugin": "provider-zenmux", "provider": "zenmux-payg", "model": "m-a", "protocols": ["embeddings", "rerank", "systemone"], "supports_images": false},
                    {"id": "c2", "plugin": "provider-std", "provider": "openai", "model": "m-b", "protocols": ["embeddings", "rerank", "systemone"], "supports_images": false}
                ]
            }
        ]
    });

    for proto in [
        "embeddings",
        "rerank",
        "systemone",
        "jev",
        "cohere_rerank",
        "openai-embeddings",
    ] {
        let env = MockEnv::new();
        env.push_jev_choice("c2", 0.99, 10);
        let mut st = State::default();

        // Step 1（prompt_digest = null）：即使开启了 decision 且有 2 个候选、has_images = true，也绝不返回 need_prompt_digest、不筛掉无图候选、不读写 mem.*
        let step1 = select_with_env(
            &cfg,
            &mut st,
            &json!({
                "op": "route",
                "model": "passthrough-group",
                "protocol": proto,
                "now_ms": 5_000,
                "session_key": "sk_passthrough",
                "first_user_hash": "abc",
                "has_images": true,
                "prompt_digest": null
            }),
            &env,
        );
        assert!(
            step1.get("need_prompt_digest").is_none(),
            "{proto} 不得请求 prompt_digest: {step1}"
        );
        assert_eq!(providers(&step1), ["zenmux-payg", "openai"]);
        assert_eq!(env.http_count(), 0, "{proto} 不得触发外部决策 HTTP 请求");
        assert_eq!(env.mem_io_counts(), (0, 0), "{proto} 不得读写亲和/熔断存储");

        // 即便调用方直接塞入 prompt_digest 对象，也仍然跳过外部决策调用，防止 /v1/systemone 递归外呼
        let with_digest = select_with_env(
            &cfg,
            &mut st,
            &json!({
                "op": "route",
                "model": "passthrough-group",
                "protocol": proto,
                "now_ms": 5_100,
                "session_key": "sk_passthrough",
                "prompt_digest": {"last_user": "query", "input_chars": 5, "truncated": false}
            }),
            &env,
        );
        assert_eq!(providers(&with_digest), ["openai", "zenmux-payg"]);
        assert_eq!(env.http_count(), 0, "{proto} 带摘要时同样不得外呼决策模型");
        assert_eq!(env.mem_io_counts(), (0, 0));
    }
}
