//! `agent-gemini-cli` 真实 `wasmi` 端到端测试（合入主插件仓后改名为 `tests/wasm.rs` 启用）。

use serde_json::json;

zenpie_plugins_test_support::define_agent_fixture!();

#[tokio::test]
async fn stage4_gemini_cli_contract_and_sync_plan() {
    let fx = Fixture::new(&[]);
    let listed = zenpie_plugins_test_support::assert_agent_stage4_contract!(
        fx,
        "gemini-cli",
        "agent-gemini-cli"
    );
    assert_eq!(listed[0]["skills_dir"], "~/.gemini/skills");

    let plan = fx
        .agent(
            "plan-sync",
            json!({
                "input": {
                    "scope": "global",
                    "gateway": {
                        "base_url": "http://127.0.0.1:3625",
                        "api_key": "zpk_gem",
                        "models": ["gemini-2.5-pro"]
                    }
                }
            }),
        )
        .await
        .expect("plan-sync");
    assert_eq!(plan["operations"][0]["path"], "~/.gemini/settings.json");
}
