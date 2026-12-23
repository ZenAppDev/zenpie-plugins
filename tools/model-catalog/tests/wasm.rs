//! `tools-model-catalog` 真实 `wasmi` Stage 4 端到端测试。

use serde_json::json;
use zenpie_plugins_test_support::Reply;

zenpie_plugins_test_support::define_fixture!();

#[tokio::test]
async fn stage4_model_catalog_streaming_refresh_304_status_and_batch_enrich() {
    let fx = Fixture::with_settings(&[], json!({"ttl_secs": 21600}));

    // 1. discover-tools 固定返回空数组，不污染 /mcp
    let disc = fx
        .call("tools", "discover-tools", json!({"ctx": {}}))
        .await
        .expect("discover-tools");
    assert_eq!(disc["tools"], json!([]));

    // 2. ui-decl#describe 返回合法声明式界面
    let desc = fx
        .call("ui-decl", "describe", json!({"module": "default"}))
        .await
        .expect("describe");
    assert_eq!(desc["layout"], "form_settings");
    assert_eq!(desc["actions"][0]["id"], "model-catalog-refresh");

    // 3. model-catalog-info 能力探测
    let info = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({"module": "default", "call": {"action": "model-catalog-info"}}),
        )
        .await
        .expect("info");
    assert_eq!(info["capability"], "model-catalog");
    assert_eq!(info["source"], "models.dev");

    // 4. 离线矩阵在未拉取 models.dev 前即可生效
    let offline = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({
                "module": "default",
                "call": {
                    "action": "model-catalog-enrich",
                    "requests": [
                        {
                            "plugin_id": "provider-custom",
                            "provider_id": "my-custom-relay",
                            "models": [{
                                "id": "claude-opus-4-7",
                                "capabilities": {"reasoning": false}
                            }]
                        },
                        {
                            "plugin_id": "provider-std",
                            "provider_id": "anthropic",
                            "models": [{"id": "claude-opus-4-7"}]
                        }
                    ]
                }
            }),
        )
        .await
        .expect("offline enrich");
    assert_eq!(offline["catalog_populated"], false);
    assert_eq!(
        offline["results"][0]["models"][0]["capabilities"]["reasoning"],
        json!(true)
    );
    assert_eq!(
        offline["results"][0]["models"][0]["reasoning_efforts"],
        json!(["low", "medium", "high", "xhigh", "max"])
    );
    assert_eq!(
        offline["results"][1]["models"][0]["reasoning_efforts"],
        json!(["low", "medium", "high", "xhigh", "max"])
    );

    // 5. 流式分块刷新 models.dev/api.json（验证 body-read-chunk + 持久化 + ETag）
    let catalog_bytes = serde_json::to_vec(&json!({
        "openai": {
            "models": {
                "gpt-5.4": {
                    "id": "gpt-5.4",
                    "limit": {"context": 200000, "output": 100000},
                    "modalities": {"input": ["text", "image"], "output": ["text"]},
                    "cost": {"input": 5.0, "output": 15.0},
                    "release_date": "2025-11-10",
                    "reasoning": true,
                    "reasoning_options": [
                        {"type": "effort", "values": ["none", "low", "medium", "high", "xhigh"]}
                    ]
                }
            }
        },
        "google": {
            "models": {
                "gemini-4-neon": {
                    "id": "gemini-4-neon",
                    "name": "Gemini 4 Neon",
                    "limit": {"context": 1000000, "output": 65536},
                    "modalities": {"input": ["text", "image"], "output": ["text"]},
                    "reasoning": true,
                    "reasoning_options": [
                        {"type": "effort", "values": ["low", "medium", "high", "xhigh"]}
                    ]
                }
            }
        }
    }))
    .expect("json");
    let mid = catalog_bytes.len() / 2;
    fx.http.push(
        Reply::raw(200, &[&catalog_bytes[..mid], &catalog_bytes[mid..]])
            .with_header("content-type", "application/json")
            .with_header("etag", "\"cat-v1\""),
    );

    let refreshed = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({
                "module": "default",
                "call": {
                    "action": "model-catalog-refresh",
                    "force": true,
                    "now_unix_secs": 10_000
                }
            }),
        )
        .await
        .expect("refresh");
    assert_eq!(refreshed["refreshed"], true);
    assert_eq!(refreshed["provider_count"], 2);
    assert_eq!(refreshed["model_count"], 2);
    assert_eq!(refreshed["etag"], "\"cat-v1\"");

    // 6. 校验状态接口
    let status = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({
                "module": "default",
                "call": {"action": "model-catalog-status", "now_unix_secs": 10_100}
            }),
        )
        .await
        .expect("status");
    assert_eq!(status["source_status"], "ready");
    assert_eq!(status["model_count"], 2);
    assert_eq!(status["stale"], false);

    // 7. 条件请求 304 Not Modified
    fx.http
        .push(Reply::raw(304, &[]).with_header("etag", "\"cat-v2\""));
    let not_mod = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({
                "module": "default",
                "call": {
                    "action": "model-catalog-refresh",
                    "force": true,
                    "now_unix_secs": 10_500
                }
            }),
        )
        .await
        .expect("304");
    assert_eq!(not_mod["refreshed"], false);
    assert_eq!(not_mod["not_modified"], true);
    assert_eq!(not_mod["etag"], "\"cat-v2\"");
    let sent = fx.http.sent();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[1].header("if-none-match"), Some("\"cat-v1\""));

    let pricing = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({
                "module": "default",
                "call": {
                    "action": "model-catalog-pricing",
                    "provider_id": "my-custom-relay",
                    "model_ids": ["gpt-5.4", "openai/gpt-5.4", "missing-model"]
                }
            }),
        )
        .await
        .expect("pricing");
    assert_eq!(pricing["catalog_populated"], json!(true));
    assert_eq!(pricing["prices"]["gpt-5.4"]["input"], json!(5.0));
    assert_eq!(pricing["prices"]["gpt-5.4"]["output"], json!(15.0));
    assert_eq!(pricing["prices"]["openai/gpt-5.4"]["output"], json!(15.0));
    assert!(pricing["prices"].get("missing-model").is_none());

    // 8. 批量富化从持久化索引读取并补全上限/模态/价格/发布日/能力标签
    let enriched = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({
                "module": "default",
                "call": {
                    "action": "model-catalog-enrich",
                    "requests": [
                        {
                            "plugin_id": "provider-zenmux",
                            "provider_id": "zenmux",
                            "models": [
                                {"id": "openai/gpt-5.4"},
                                {"id": "google/gemini-4-neon"},
                                {"id": "deepseek/deepseek-v4.1-flash"}
                            ]
                        },
                        {
                            "plugin_id": "provider-custom",
                            "provider_id": "my-custom-relay",
                            "models": [
                                {
                                    "id": "[vip]gpt-5.4",
                                    "capabilities": {"reasoning": false}
                                }
                            ]
                        }
                    ]
                }
            }),
        )
        .await
        .expect("enrich");
    assert_eq!(enriched["catalog_populated"], true);
    assert_eq!(enriched["has_catalog_misses"], true);
    assert_eq!(
        enriched["results"][0]["models"][1]["capabilities"]["catalog_name"],
        "Gemini 4 Neon"
    );
    let gpt = &enriched["results"][0]["models"][0];
    assert_eq!(gpt["limit"], json!({"context": 200_000, "output": 100_000}));
    assert_eq!(
        gpt["pricing"],
        json!({"input": 5.0, "output": 15.0, "source": "catalog"})
    );
    assert_eq!(gpt["release_date"], "2025-11-10");
    assert_eq!(gpt["supports_vision"], true);
    assert_eq!(gpt["supports_reasoning"], true);
    assert_eq!(
        gpt["reasoning_efforts"],
        json!(["none", "low", "medium", "high", "xhigh"])
    );
    let ds_v41 = &enriched["results"][0]["models"][2];
    assert_eq!(ds_v41["supports_reasoning"], true);
    assert_eq!(
        ds_v41["reasoning_efforts"],
        json!(["none", "low", "high", "max"])
    );
    let custom_gpt = &enriched["results"][1]["models"][0];
    assert_eq!(custom_gpt["capabilities"]["reasoning"], json!(true));
    assert_eq!(
        custom_gpt["reasoning_efforts"],
        json!(["none", "low", "medium", "high", "xhigh"])
    );
}
