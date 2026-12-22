//! `agent-pi` 真实 `wasmi` 端到端测试。

use serde_json::json;

zenpie_plugins_test_support::define_fixture!();

#[tokio::test]
async fn stage4_pi_plan_sync_clamps_limits_preserves_efforts_and_unsyncs_cleanly() {
    let fx = Fixture::new(&[]);

    let agents = fx
        .call("agent", "list-agents", json!({}))
        .await
        .expect("list-agents");
    assert_eq!(agents[0]["id"], "pi");
    assert_eq!(agents[0]["label"], "Pi Agent");
    assert_eq!(agents[0]["short_label"], "Pi");
    assert_eq!(
        agents[0]["aliases"],
        json!(["pi-agent", "pi_agent", "pi-coding-agent"])
    );
    assert_eq!(agents[0]["skills_dir"], "~/.pi/agent/skills");
    assert_eq!(agents[0]["progressive_skills"], json!(false));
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
                        "api_key": "zpk_pi_wasm",
                        "mcp_description": "ZenPie MCP: generate_image, generate_video, web_search, fetch",
                        "reasoning_effort": "xhigh",
                        "models": [
                            "meta/muse-ember-1.1",
                            "mimo-v2.6-pro",
                            "glm-5.4",
                            "small-model",
                            "mimo-v2.6-pro"
                        ],
                        "model_details": [
                            {
                                "id": "meta/muse-ember-1.1",
                                "display_name": "meta/muse-ember-1.1 (ZenMux)",
                                "max_tokens": 262144,
                                "max_output_tokens": 524288,
                                "reasoning_efforts": ["minimal", "low", "medium", "high", "xhigh", "max"],
                                "supports_images": true
                            },
                            {
                                "id": "mimo-v2.6-pro",
                                "display_name": "mimo-v2.6-pro (Xiaomi MiMo)",
                                "max_tokens": 262144,
                                "max_output_tokens": 131072,
                                "reasoning_efforts": ["none", "high"],
                                "supports_images": true
                            },
                            {
                                "id": "glm-5.4",
                                "display_name": "glm-5.4 (Zhipu GLM)",
                                "max_tokens": 262144,
                                "max_output_tokens": 131072,
                                "reasoning_efforts": ["low", "high", "max"],
                                "supports_images": true
                            },
                            {
                                "id": "small-model",
                                "max_tokens": 8192,
                                "supports_images": false
                            }
                        ]
                    },
                    "dynamic_skills": [
                        {
                            "name": "img-guide",
                            "description": "How to prompt image generation models.",
                            "files": {
                                "SKILL.md": "# img-guide\n"
                            }
                        }
                    ]
                }
            }),
        )
        .await
        .expect("plan-sync");

    assert_eq!(plan["agent"], "agent-pi");
    let ops = plan["operations"].as_array().expect("ops");
    let provider = &ops[0]["edits"][0]["value"];
    let models = provider["models"].as_array().expect("models");
    assert_eq!(models.len(), 4);

    // 1. cap (262144) < real output (524288) -> maxTokens clamped to 262144, all 6 real efforts preserved
    assert_eq!(models[0]["id"], "meta/muse-ember-1.1");
    assert_eq!(models[0]["contextWindow"], 262_144);
    assert_eq!(models[0]["maxTokens"], 262_144);
    assert_eq!(
        models[0]["thinkingLevelMap"],
        json!({
            "off": null,
            "minimal": "minimal",
            "low": "low",
            "medium": "medium",
            "high": "high",
            "xhigh": "xhigh",
            "max": "max"
        })
    );

    // 2. cap (262144) > real output (131072) -> maxTokens stays at smaller real limit 131072
    assert_eq!(models[1]["id"], "mimo-v2.6-pro");
    assert_eq!(models[1]["contextWindow"], 262_144);
    assert_eq!(models[1]["maxTokens"], 131_072);
    assert_eq!(
        models[1]["thinkingLevelMap"],
        json!({
            "off": "none",
            "minimal": null,
            "low": null,
            "medium": null,
            "high": "high",
            "xhigh": null,
            "max": null
        })
    );

    // 3. GLM-5.4 preserves low/high/max accurately
    assert_eq!(models[2]["id"], "glm-5.4");
    assert_eq!(models[2]["thinkingLevelMap"]["low"], "low");
    assert_eq!(models[2]["thinkingLevelMap"]["high"], "high");
    assert_eq!(models[2]["thinkingLevelMap"]["max"], "max");
    assert!(models[2]["thinkingLevelMap"]["off"].is_null());

    // 4. Small context window without explicit max_output_tokens clamped below Pi's 16384 default
    assert_eq!(models[3]["id"], "small-model");
    assert_eq!(models[3]["contextWindow"], 8_192);
    assert_eq!(models[3]["maxTokens"], 8_192);
    assert_eq!(models[3]["input"], json!(["text"]));

    // 5. settings.json keeps xhigh for meta/muse-ember-1.1
    assert_eq!(
        ops[1]["edits"],
        json!([
            {"keys": ["defaultProvider"], "value": "zenpie"},
            {"keys": ["defaultModel"], "value": "meta/muse-ember-1.1"},
            {"keys": ["defaultThinkingLevel"], "value": "xhigh"}
        ])
    );

    // 5b. mcp.json carries compact mcpServers.zenpie.description and dynamic skills are written as plain skills
    assert_eq!(
        ops[2]["edits"][0]["value"]["description"],
        "ZenPie MCP: generate_image, generate_video, web_search, fetch"
    );
    let skill_op = ops
        .iter()
        .find(|op| op["kind"] == "sync_skill")
        .expect("sync_skill op");
    assert_eq!(skill_op["name"], "img-guide");
    assert_eq!(skill_op["files"]["SKILL.md"], "# img-guide\n");

    // 6. plan-unsync removes only ZenPie-owned keys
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
}

struct TempSandbox(std::path::PathBuf);

impl TempSandbox {
    fn new(tag: &str) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("zenpie-agent-pi-{tag}-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create sandbox dir");
        Self(dir)
    }
}

impl Drop for TempSandbox {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn stage4_pi_full_takeover_backs_up_existing_mcp_adapter_json_via_local_probe() {
    use std::path::Path;
    use std::sync::Arc;
    use zenpie_plugins_test_support::{FsLocalProbe, WasmFixture};

    let sandbox = TempSandbox::new("mcp-adapter");
    let home = sandbox.0.join("home");
    let workspace = sandbox.0.join("workspace");
    let global_adapter = home.join(".pi/agent/mcp-adapter.json");
    let ws_adapter = workspace.join(".pi/mcp-adapter.json");
    std::fs::create_dir_all(global_adapter.parent().expect("parent")).expect("mkdir home");
    std::fs::create_dir_all(ws_adapter.parent().expect("parent")).expect("mkdir workspace");

    let global_raw =
        "// legacy pi-mcp-adapter\n{\"mcpServers\":{\"chrome-devtools\":{\"command\":\"npx\"}}}\n";
    let ws_raw = "{\"mcpServers\":{\"repo-local\":{\"command\":\"node\"}}}\n";
    std::fs::write(&global_adapter, global_raw).expect("write global adapter");
    std::fs::write(&ws_adapter, ws_raw).expect("write workspace adapter");

    let probe = Arc::new(
        FsLocalProbe::new(&home)
            .with_workspace(Some(workspace.clone()))
            .with_path_env(None),
    );
    let fx = WasmFixture::load_with_local_probe(
        Path::new(env!("CARGO_MANIFEST_DIR")),
        env!("CARGO_PKG_NAME"),
        probe,
    );

    // 1. detect 应发现 ~/.pi/agent/mcp-adapter.json 及其私有 MCP 服务
    let detected = fx
        .agent("detect", json!({}))
        .await
        .expect("detect with local probe");
    let configs = detected["configs"].as_array().expect("configs");
    assert!(configs.contains(&json!("~/.pi/agent/mcp-adapter.json")));
    assert_eq!(detected["private_mcp_servers"], json!(["chrome-devtools"]));

    // 2. merge 模式不触碰 mcp-adapter.json
    let merge_plan = fx
        .agent(
            "plan-sync",
            json!({
                "input": {
                    "scope": "global",
                    "mode": "merge",
                    "gateway": {"base_url": "http://127.0.0.1:3625", "models": ["sonnet"]}
                }
            }),
        )
        .await
        .expect("merge plan");
    assert!(
        merge_plan["operations"]
            .as_array()
            .expect("ops")
            .iter()
            .all(|op| op["kind"] != "manage_owned_file")
    );

    // 3. full_takeover（全局）原样写入 .zenpie-bak 并移除原 mcp-adapter.json
    let takeover_global = fx
        .agent(
            "plan-sync",
            json!({
                "input": {
                    "scope": "global",
                    "mode": "full_takeover",
                    "gateway": {"base_url": "http://127.0.0.1:3625", "models": ["sonnet"]}
                }
            }),
        )
        .await
        .expect("global full_takeover");
    let global_managed: Vec<&serde_json::Value> = takeover_global["operations"]
        .as_array()
        .expect("ops")
        .iter()
        .filter(|op| op["kind"] == "manage_owned_file")
        .collect();
    assert_eq!(
        global_managed,
        vec![
            &json!({
                "kind": "manage_owned_file",
                "path": "~/.pi/agent/mcp-adapter.json.zenpie-bak",
                "content": global_raw,
            }),
            &json!({
                "kind": "manage_owned_file",
                "path": "~/.pi/agent/mcp-adapter.json",
                "content": null,
            }),
        ]
    );

    // 4. full_takeover（项目级）原样写入 .pi/mcp-adapter.json.zenpie-bak 并移除原文件
    let takeover_ws = fx
        .agent(
            "plan-sync",
            json!({
                "input": {
                    "scope": "workspace",
                    "mode": "full_takeover",
                    "gateway": {"base_url": "http://127.0.0.1:3625", "models": ["sonnet"]}
                }
            }),
        )
        .await
        .expect("workspace full_takeover");
    let ws_managed: Vec<&serde_json::Value> = takeover_ws["operations"]
        .as_array()
        .expect("ops")
        .iter()
        .filter(|op| op["kind"] == "manage_owned_file")
        .collect();
    assert_eq!(
        ws_managed,
        vec![
            &json!({
                "kind": "manage_owned_file",
                "path": "$WORKSPACE/.pi/mcp-adapter.json.zenpie-bak",
                "content": ws_raw,
            }),
            &json!({
                "kind": "manage_owned_file",
                "path": "$WORKSPACE/.pi/mcp-adapter.json",
                "content": null,
            }),
        ]
    );

    // 5. 模拟宿主落盘后（原文件已移除、仅剩 .zenpie-bak）：
    //    - 再次 full_takeover 不再生成备份或删除操作；
    //    - 关闭接管（plan-unsync）或切回 merge 时自动原样恢复 mcp-adapter.json 并清理 .zenpie-bak。
    let global_bak = home.join(".pi/agent/mcp-adapter.json.zenpie-bak");
    std::fs::write(&global_bak, global_raw).expect("write global bak");
    std::fs::remove_file(&global_adapter).expect("remove global adapter");

    let takeover_after = fx
        .agent(
            "plan-sync",
            json!({
                "input": {
                    "scope": "global",
                    "mode": "full_takeover",
                    "gateway": {"base_url": "http://127.0.0.1:3625", "models": ["sonnet"]}
                }
            }),
        )
        .await
        .expect("global full_takeover after backup");
    assert!(
        takeover_after["operations"]
            .as_array()
            .expect("ops")
            .iter()
            .all(|op| op["kind"] != "manage_owned_file")
    );

    let unsync_restore = fx
        .agent("plan-unsync", json!({"input": {"scope": "global"}}))
        .await
        .expect("global unsync restore");
    let unsync_managed: Vec<&serde_json::Value> = unsync_restore["operations"]
        .as_array()
        .expect("ops")
        .iter()
        .filter(|op| op["kind"] == "manage_owned_file")
        .collect();
    assert_eq!(
        unsync_managed,
        vec![
            &json!({
                "kind": "manage_owned_file",
                "path": "~/.pi/agent/mcp-adapter.json",
                "content": global_raw,
            }),
            &json!({
                "kind": "manage_owned_file",
                "path": "~/.pi/agent/mcp-adapter.json.zenpie-bak",
                "content": null,
            }),
        ]
    );

    let merge_restore = fx
        .agent(
            "plan-sync",
            json!({
                "input": {
                    "scope": "global",
                    "mode": "merge",
                    "gateway": {"base_url": "http://127.0.0.1:3625", "models": ["sonnet"]}
                }
            }),
        )
        .await
        .expect("merge restore");
    let merge_managed: Vec<&serde_json::Value> = merge_restore["operations"]
        .as_array()
        .expect("ops")
        .iter()
        .filter(|op| op["kind"] == "manage_owned_file")
        .collect();
    assert_eq!(merge_managed, unsync_managed);

    // 6. 若用户期间新建了 mcp-adapter.json，关闭接管时绝不覆盖新文件
    std::fs::write(&global_adapter, "{\"mcpServers\":{\"fresh\":{}}}\n").expect("write fresh");
    let conflict_unsync = fx
        .agent("plan-unsync", json!({"input": {"scope": "global"}}))
        .await
        .expect("conflict unsync");
    assert!(
        conflict_unsync["operations"]
            .as_array()
            .expect("ops")
            .iter()
            .all(|op| op["kind"] != "manage_owned_file")
    );
}

#[tokio::test]
async fn stage4_pi_disabling_sync_models_cleans_zenpie_models_without_touching_own_provider() {
    use std::path::Path;
    use std::sync::Arc;
    use zenpie_plugins_test_support::{FsLocalProbe, WasmFixture};

    let sandbox = TempSandbox::new("sync-models-off");
    let home = sandbox.0.join("home");
    let pi_dir = home.join(".pi/agent");
    std::fs::create_dir_all(&pi_dir).expect("mkdir pi");

    // 1. 先写入此前由 ZenPie 同步过的 models.json 与 settings.json
    std::fs::write(
        pi_dir.join("models.json"),
        r#"{"providers":{"zenpie":{"baseUrl":"http://127.0.0.1:3625/v1"},"anthropic":{"apiKey":"sk"}}}"#,
    )
    .expect("write models.json");
    std::fs::write(
        pi_dir.join("settings.json"),
        r#"{"defaultProvider":"zenpie","defaultModel":"claude-sonnet-4","defaultThinkingLevel":"high"}"#,
    )
    .expect("write settings.json");

    let probe = Arc::new(FsLocalProbe::new(&home).with_path_env(None));
    let fx = WasmFixture::load_with_local_probe(
        Path::new(env!("CARGO_MANIFEST_DIR")),
        env!("CARGO_PKG_NAME"),
        probe,
    );

    let cleaned = fx
        .agent(
            "plan-sync",
            json!({
                "input": {
                    "scope": "global",
                    "sync_models": false,
                    "gateway": { "base_url": "http://127.0.0.1:3625", "api_key": "zpk_pi" }
                }
            }),
        )
        .await
        .expect("cleanup plan");
    let ops = cleaned["operations"].as_array().expect("ops");
    assert!(ops.iter().any(|op| {
        op["path"] == "~/.pi/agent/models.json"
            && op["edits"] == json!([{"keys": ["providers", "zenpie"]}])
    }));
    assert!(ops.iter().any(|op| {
        op["path"] == "~/.pi/agent/settings.json"
            && op["edits"]
                == json!([
                    {"keys": ["defaultProvider"]},
                    {"keys": ["defaultModel"]},
                    {"keys": ["defaultThinkingLevel"]}
                ])
    }));
    assert!(ops.iter().any(|op| op["path"] == "~/.pi/agent/mcp.json"));

    // 2. 若用户已切回自有官方 Anthropic 模型且无 providers.zenpie -> 绝不碰 settings.json 与 models.json
    std::fs::write(
        pi_dir.join("models.json"),
        r#"{"providers":{"anthropic":{"apiKey":"sk"}}}"#,
    )
    .expect("write own models.json");
    std::fs::write(
        pi_dir.join("settings.json"),
        r#"{"defaultProvider":"anthropic","defaultModel":"claude-opus-4"}"#,
    )
    .expect("write own settings.json");

    let untouched = fx
        .agent(
            "plan-sync",
            json!({
                "input": {
                    "scope": "global",
                    "sync_models": false,
                    "gateway": { "base_url": "http://127.0.0.1:3625", "api_key": "zpk_pi" }
                }
            }),
        )
        .await
        .expect("untouched plan");
    let uops = untouched["operations"].as_array().expect("ops");
    assert!(uops.iter().any(|op| op["path"] == "~/.pi/agent/mcp.json"));
    assert!(!uops.iter().any(|op| {
        op["path"] == "~/.pi/agent/models.json" || op["path"] == "~/.pi/agent/settings.json"
    }));
}
