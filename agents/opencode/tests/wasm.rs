//! `agent-opencode` 真实 `wasmi` 端到端测试。

use serde_json::json;

zenpie_plugins_test_support::define_agent_fixture!();

#[tokio::test]
async fn stage4_opencode_contract_vision_and_effort_clamping() {
    let fx = Fixture::new(&[]);
    let listed = zenpie_plugins_test_support::assert_agent_stage4_contract!(
        fx,
        "opencode",
        "agent-opencode"
    );
    assert_eq!(listed[0]["skills_dir"], "~/.config/opencode/skills");

    let plan = fx
        .agent(
            "plan-sync",
            json!({
                "input": {
                    "scope": "global",
                    "gateway": {
                        "base_url": "http://127.0.0.1:3625",
                        "reasoning_effort": "high",
                        "models": ["openai/gpt-4o-mini", "anthropic/claude-sonnet-4", "openai/gpt-4o-mini"],
                        "model_details": [
                            {
                                "id": "openai/gpt-4o-mini",
                                "supports_images": true,
                                "max_tokens": 8192
                            },
                            {
                                "id": "anthropic/claude-sonnet-4",
                                "supports_images": true,
                                "reasoning_efforts": ["low", "medium", "high"]
                            }
                        ]
                    }
                }
            }),
        )
        .await
        .expect("plan-sync");
    let edits = plan["operations"][0]["edits"].as_array().expect("edits");
    let models = &edits[0]["value"]["models"];
    assert_eq!(
        models["openai/gpt-4o-mini"]["capabilities"]["input"],
        json!(["text", "image"])
    );
    assert_eq!(
        models["openai/gpt-4o-mini"]["limit"],
        json!({"context": 8192, "output": 8192})
    );
    // Default model does not declare reasoning efforts -> omit `#high` suffix.
    assert_eq!(
        edits[2],
        json!({"keys": ["model"], "value": "zenpie/openai/gpt-4o-mini"})
    );
}
