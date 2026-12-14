//! `agent-dsh` 真实 `wasmi` 端到端测试。

use serde_json::json;

zenpie_plugins_test_support::define_agent_fixture!();

#[tokio::test]
async fn stage4_dsh_contract_and_sync_plan() {
    let fx = Fixture::new(&[]);
    let listed = zenpie_plugins_test_support::assert_agent_stage4_contract!(fx, "dsh", "agent-dsh");
    assert_eq!(listed[0]["skills_dir"], "$CONFIG_DIR/dsh/skills");

    let plan = fx
        .agent(
            "plan-sync",
            json!({
                "input": {
                    "scope": "global",
                    "gateway": {
                        "base_url": "http://127.0.0.1:3625",
                        "api_key": "zpk_dsh_wasm",
                        "models": ["claude-sonnet-4"]
                    }
                }
            }),
        )
        .await
        .expect("plan-sync");
    assert_eq!(plan["operations"][0]["path"], "$CONFIG_DIR/dsh/config.toml");
    assert_eq!(plan["operations"][0]["format"], "toml");
}
