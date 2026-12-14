//! `agent-codex` 真实 `wasmi` 端到端测试。

use serde_json::json;

zenpie_plugins_test_support::define_agent_fixture!();

#[tokio::test]
async fn stage4_codex_contract_and_unsync_cleans_takeover_keys() {
    let fx = Fixture::new(&[]);
    let listed =
        zenpie_plugins_test_support::assert_agent_stage4_contract!(fx, "codex", "agent-codex");
    assert_eq!(listed[0]["skills_dir"], "~/.codex/skills");

    let synced = fx
        .agent(
            "plan-sync",
            json!({
                "input": {
                    "scope": "global",
                    "gateway": {
                        "base_url": "http://127.0.0.1:3625",
                        "api_key": "zpk_codex_wasm",
                        "models": ["gpt-5.4"],
                        "reasoning_effort": "high"
                    }
                }
            }),
        )
        .await
        .expect("plan-sync");
    let sync_edits = synced["operations"][0]["edits"].as_array().expect("edits");
    assert!(sync_edits.contains(&json!({
        "keys": ["model_providers", "zenpie", "wire_api"],
        "value": "responses"
    })));
    assert!(sync_edits.contains(&json!({
        "keys": ["model_providers", "zenpie", "experimental_bearer_token"],
        "value": "zpk_codex_wasm"
    })));
    assert!(sync_edits.contains(&json!({
        "keys": ["model_provider"],
        "value": "zenpie"
    })));

    let unsync = fx
        .agent("plan-unsync", json!({"input": {"scope": "global"}}))
        .await
        .expect("plan-unsync");
    let edits = unsync["operations"][0]["edits"].as_array().expect("edits");
    assert!(edits.contains(&json!({"keys": ["model_providers", "zenpie"]})));
    assert!(edits.contains(&json!({"keys": ["model_provider"]})));
    assert!(edits.contains(&json!({"keys": ["model"]})));
    assert!(edits.contains(&json!({"keys": ["model_reasoning_effort"]})));
}
