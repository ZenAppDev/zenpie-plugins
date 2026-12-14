//! `agent-claude` 真实 `wasmi` 端到端测试。

use serde_json::json;

zenpie_plugins_test_support::define_agent_fixture!();

#[tokio::test]
async fn stage4_claude_contract_and_sync_plan() {
    let fx = Fixture::new(&[]);
    let listed =
        zenpie_plugins_test_support::assert_agent_stage4_contract!(fx, "claude", "agent-claude");
    assert_eq!(listed[0]["skills_dir"], "~/.claude/skills");
    assert_eq!(
        listed[0]["rules_paths"],
        json!(["~/.claude/CLAUDE.md", "$WORKSPACE/CLAUDE.md"])
    );

    let plan = fx
        .agent(
            "plan-sync",
            json!({
                "input": {
                    "scope": "global",
                    "mode": "full_takeover",
                    "gateway": {
                        "base_url": "http://127.0.0.1:3625",
                        "api_key": "zpk_claude_wasm",
                        "models": ["claude-sonnet-4"],
                        "reasoning_effort": "max"
                    }
                }
            }),
        )
        .await
        .expect("plan-sync");
    let ops = plan["operations"].as_array().expect("ops");
    assert_eq!(ops[0]["path"], "~/.claude.json");
    assert!(
        ops[0]["edits"]
            .as_array()
            .expect("edits")
            .contains(&json!({"keys": ["hasCompletedOnboarding"], "value": true}))
    );
    assert_eq!(ops[1]["path"], "~/.claude/settings.json");
    let settings_edits = ops[1]["edits"].as_array().expect("edits");
    assert!(settings_edits.contains(&json!({"keys": ["model"], "value": "claude-sonnet-4"})));
    assert!(settings_edits.contains(&json!({
        "keys": ["env", "CLAUDE_CODE_EFFORT_LEVEL"],
        "value": "max"
    })));
    assert!(settings_edits.contains(&json!({
        "keys": ["modelSettings"],
        "value": { "claude-sonnet-4": { "effortLevel": "max" } }
    })));
    assert!(settings_edits.contains(&json!({
        "keys": ["env", "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC"],
        "value": "1"
    })));

    let unsync = fx
        .agent("plan-unsync", json!({"input": {"scope": "global"}}))
        .await
        .expect("plan-unsync");
    let unsync_ops = unsync["operations"].as_array().expect("unsync ops");
    assert!(
        !unsync_ops[0]["edits"]
            .as_array()
            .expect("edits")
            .iter()
            .any(|e| e["keys"] == json!(["hasCompletedOnboarding"]))
    );
    assert!(
        unsync_ops[1]["edits"]
            .as_array()
            .expect("edits")
            .contains(&json!({"keys": ["model"]}))
    );
}
