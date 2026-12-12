//! `agent-omp` 真实 `wasmi` 端到端测试。

use serde_json::json;

zenpie_plugins_test_support::define_fixture!();

#[tokio::test]
async fn stage4_omp_plan_sync_writes_yaml_models_roles_mcp_and_unsyncs_cleanly() {
    let fx = Fixture::new(&[]);

    let agents = fx
        .call("agent", "list-agents", json!({}))
        .await
        .expect("list-agents");
    assert_eq!(agents[0]["id"], "omp");
    assert_eq!(agents[0]["label"], "Oh My Pi");
    assert_eq!(agents[0]["short_label"], "OMP");
    assert_eq!(agents[0]["aliases"], json!(["oh-my-pi", "oh_my_pi"]));
    assert_eq!(agents[0]["skills_dir"], "~/.omp/agent/skills");
    assert_eq!(agents[0]["scopes"], json!(["global", "workspace"]));

    let plan = fx
        .call(
            "agent",
            "plan-sync",
            json!({
                "input": {
                    "scope": "global",
                    "gateway": {
                        "base_url": "http://127.0.0.1:3625",
                        "api_key": "zpk_omp_wasm",
                        "reasoning_effort": "xhigh",
                        "models": [
                            "claude-sonnet-4",
                            "glm-5.4",
                            "small-model",
                            "glm-5.4"
                        ],
                        "model_details": [
                            {
                                "id": "claude-sonnet-4",
                                "display_name": "Claude Sonnet 4 (Anthropic)",
                                "max_tokens": 200_000,
                                "max_output_tokens": 262_144,
                                "reasoning_efforts": ["minimal", "low", "medium", "high", "xhigh", "max"],
                                "supports_images": true
                            },
                            {
                                "id": "glm-5.4",
                                "display_name": "GLM-5.4 (Zhipu)",
                                "max_tokens": 262_144,
                                "max_output_tokens": 131_072,
                                "reasoning_efforts": ["none", "low", "high", "max"],
                                "supports_images": true
                            },
                            {
                                "id": "small-model",
                                "max_tokens": 8_192,
                                "supports_images": false
                            }
                        ]
                    }
                }
            }),
        )
        .await
        .expect("plan-sync");

    assert_eq!(plan["agent"], "agent-omp");
    let ops = plan["operations"].as_array().expect("ops");

    // 1. models.yml (YAML)
    assert_eq!(ops[0]["path"], "~/.omp/agent/models.yml");
    assert_eq!(ops[0]["format"], "yaml");
    let provider = &ops[0]["edits"][0]["value"];
    assert_eq!(provider["auth"], "apiKey");
    assert_eq!(provider["apiKey"], "zpk_omp_wasm");
    assert!(provider.get("name").is_none());
    let models = provider["models"].as_array().expect("models");
    assert_eq!(models.len(), 3);
    assert_eq!(models[0]["id"], "claude-sonnet-4");
    assert_eq!(models[0]["contextWindow"], 200_000);
    assert_eq!(models[0]["maxTokens"], 200_000);
    assert_eq!(
        models[0]["thinking"],
        json!({
            "mode": "effort",
            "efforts": ["minimal", "low", "medium", "high", "xhigh", "max"]
        })
    );
    assert_eq!(models[1]["id"], "glm-5.4");
    assert_eq!(models[1]["maxTokens"], 131_072);
    assert_eq!(
        models[1]["thinking"],
        json!({
            "mode": "effort",
            "efforts": ["low", "high", "max"]
        })
    );
    assert_eq!(models[2]["id"], "small-model");
    assert_eq!(models[2]["maxTokens"], 8_192);
    assert_eq!(models[2]["input"], json!(["text"]));

    // 2. config.yml (YAML)
    assert_eq!(ops[1]["path"], "~/.omp/agent/config.yml");
    assert_eq!(ops[1]["format"], "yaml");
    assert_eq!(
        ops[1]["edits"],
        json!([
            {"keys": ["modelRoles", "default"], "value": "zenpie/claude-sonnet-4"},
            {"keys": ["defaultThinkingLevel"], "value": "xhigh"}
        ])
    );

    // 3. mcp.json (JSONC)
    assert_eq!(ops[2]["path"], "~/.omp/agent/mcp.json");
    assert_eq!(ops[2]["format"], "jsonc");
    assert_eq!(
        ops[2]["edits"][0]["value"],
        json!({
            "type": "http",
            "url": "http://127.0.0.1:3625/mcp",
            "headers": {"Authorization": "Bearer zpk_omp_wasm"}
        })
    );

    // 4. plan-unsync removes only ZenPie-owned keys
    let unsync = fx
        .call(
            "agent",
            "plan-unsync",
            json!({"input": {"scope": "global"}}),
        )
        .await
        .expect("plan-unsync");
    assert_eq!(
        unsync["operations"][0]["edits"],
        json!([{"keys": ["providers", "zenpie"]}])
    );
    assert_eq!(
        unsync["operations"][1]["edits"],
        json!([
            {"keys": ["modelRoles", "default"]},
            {"keys": ["defaultThinkingLevel"]}
        ])
    );
}
