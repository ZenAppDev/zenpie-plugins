//! `agent-kiro-crew` 真实 `wasmi` 端到端测试（合入主插件仓后改名为 `tests/wasm.rs` 启用）。

use serde_json::json;

zenpie_plugins_test_support::define_agent_fixture!();

#[tokio::test]
async fn stage4_kiro_crew_contract_and_sync_plan() {
    let fx = Fixture::new(&[]);
    let listed = zenpie_plugins_test_support::assert_agent_stage4_contract!(
        fx,
        "kiro-crew",
        "agent-kiro-crew"
    );
    assert_eq!(listed[0]["skills_dir"], "~/.kiro/skills");

    let plan = fx
        .agent(
            "plan-sync",
            json!({
                "input": {
                    "scope": "global",
                    "gateway": {
                        "base_url": "http://127.0.0.1:3625",
                        "api_key": "zpk_kc",
                        "models": ["claude-sonnet-4.5"]
                    }
                }
            }),
        )
        .await
        .expect("plan-sync");
    assert_eq!(plan["operations"][0]["path"], "~/.kiro-crew/config.json");
}
