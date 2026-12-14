//! `agent-zed` 真实 `wasmi` 端到端测试。

use serde_json::json;

zenpie_plugins_test_support::define_agent_fixture!();

#[tokio::test]
async fn stage4_zed_contract_auth_delivery_and_model_clamping() {
    let fx = Fixture::new(&[]);
    let listed = zenpie_plugins_test_support::assert_agent_stage4_contract!(fx, "zed", "agent-zed");
    assert_eq!(listed[0]["skills_dir"], "$CONFIG_DIR/zed/prompts");
    assert_eq!(listed[0]["auth_delivery"]["kind"], "desktop_key_store");
    assert_eq!(listed[0]["auth_delivery"]["agent_key_id"], "zed");
    assert_eq!(
        listed[0]["auth_delivery"]["keychain_account_template"],
        "zed:url={api_url}"
    );

    let plan = fx
        .agent(
            "plan-sync",
            json!({
                "input": {
                    "scope": "global",
                    "gateway": {
                        "base_url": "http://127.0.0.1:3625",
                        "models": ["small-text", "small-text"],
                        "model_details": [
                            {
                                "id": "small-text",
                                "max_tokens": 8192,
                                "supports_images": false
                            }
                        ]
                    }
                }
            }),
        )
        .await
        .expect("plan-sync");
    let edits = plan["operations"][0]["edits"].as_array().expect("edits");
    let models = edits[0]["value"]["available_models"]
        .as_array()
        .expect("available_models");
    assert_eq!(models.len(), 1);
    assert_eq!(models[0]["max_tokens"], 8192);
    assert_eq!(models[0]["max_output_tokens"], 8192);
    assert_eq!(models[0]["capabilities"]["images"], false);
}
