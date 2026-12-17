//! `agent-agy` 真实 `wasmi` 端到端测试。

use serde_json::{Value, json};

zenpie_plugins_test_support::define_agent_fixture!();

struct TempSandbox(std::path::PathBuf);

impl TempSandbox {
    fn new(tag: &str) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("zenpie-agent-agy-{tag}-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create sandbox dir");
        Self(dir)
    }
}

impl Drop for TempSandbox {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn parse_zenpie_settings(plan: &Value) -> Value {
    let op = plan["operations"]
        .as_array()
        .expect("operations")
        .iter()
        .find(|op| {
            op["kind"] == "manage_owned_file"
                && op["path"] == "~/.gemini/antigravity-cli/zenpie-settings.json"
        })
        .expect("zenpie-settings.json op");
    serde_json::from_str(op["content"].as_str().expect("content")).expect("valid json")
}

#[tokio::test]
async fn stage4_agy_contract_thinking_levels_and_unsync() {
    let fx = Fixture::new(&[]);
    let listed = zenpie_plugins_test_support::assert_agent_stage4_contract!(fx, "agy", "agent-agy");
    assert_eq!(listed[0]["label"], "Antigravity CLI");
    assert_eq!(listed[0]["short_label"], "AGY");
    assert_eq!(
        listed[0]["aliases"],
        json!(["antigravity-cli", "antigravity", "antigravity_cli"])
    );
    assert_eq!(listed[0]["skills_dir"], "~/.gemini/config/skills");
    assert_eq!(listed[0]["auth_delivery"]["kind"], "env_vars");
    assert_eq!(listed[0]["auth_delivery"]["agent_key_id"], "agy");
    assert_eq!(
        listed[0]["launch"],
        json!({
            "env": {
                "GEMINI_API_KEY": "{key}",
                "GOOGLE_GEMINI_BASE_URL": "{url}",
            },
            "args": ["--settings", "{config}"],
            "config_path": "~/.gemini/antigravity-cli/zenpie-settings.json",
            "model_field": "model",
            "model_flag": "--model",
            "plain_args": ["remote-control", "--remote-control", "-remote-control"],
        })
    );

    let plan = fx
        .agent(
            "plan-sync",
            json!({
                "input": {
                    "scope": "global",
                    "gateway": {
                        "base_url": "http://127.0.0.1:3625",
                        "api_key": "zpk_agy_wasm",
                        "reasoning_effort": "high",
                        "models": ["sf/gemini-4-neon", "kimi/k2"],
                        "model_details": [
                            {
                                "id": "sf/gemini-4-neon",
                                "reasoning_efforts": ["low", "medium", "high", "xhigh"]
                            },
                            {
                                "id": "kimi/k2",
                                "reasoning_efforts": ["none", "high"]
                            }
                        ]
                    },
                    "dynamic_skills": [
                        {
                            "name": "img-guide",
                            "description": "How to prompt image generation models.",
                            "files": { "SKILL.md": "# img-guide\n" }
                        }
                    ]
                }
            }),
        )
        .await
        .expect("plan-sync");

    let doc = parse_zenpie_settings(&plan);
    assert_eq!(doc["model"], "zenpie/sf/gemini-4-neon:high");
    assert_eq!(doc["modelProvider"], "gemini");
    assert_eq!(
        doc["customModelsConfig"]["customModels"]["zenpie/sf/gemini-4-neon:xhigh"],
        json!({
            "apiProvider": "API_PROVIDER_GOOGLE_GEMINI",
            "modelName": "sf/gemini-4-neon",
            "thinkingLevel": "xhigh"
        })
    );
    assert!(
        doc["customModelsConfig"]["customModels"]
            .get("zenpie/kimi/k2:high")
            .is_none(),
        "仅 1 档 agy 思考强度的模型不应展开 :level 变体"
    );

    let ops = plan["operations"].as_array().expect("ops");
    assert_eq!(ops[1]["path"], "~/.gemini/config/mcp_config.json");
    assert_eq!(
        ops[1]["edits"][0]["value"],
        json!({
            "url": "http://127.0.0.1:3625/mcp",
            "headers": { "Authorization": "Bearer zpk_agy_wasm" }
        })
    );
    assert_eq!(ops[2]["kind"], "sync_skill");
    assert_eq!(ops[2]["name"], "zenpie-skills");
    assert_eq!(ops[2]["target"], "~/.gemini/config/skills");

    let unsync = fx
        .agent("plan-unsync", json!({ "input": { "scope": "global" } }))
        .await
        .expect("plan-unsync");
    assert_eq!(
        unsync["operations"][0],
        json!({
            "kind": "manage_owned_file",
            "path": "~/.gemini/antigravity-cli/zenpie-settings.json",
            "content": null
        })
    );
}

#[tokio::test]
async fn stage4_agy_carries_user_custom_models_and_detects_private_mcp_via_local_probe() {
    use std::path::Path;
    use std::sync::Arc;
    use zenpie_plugins_test_support::{FsLocalProbe, WasmFixture};

    let sandbox = TempSandbox::new("local-probe");
    let home = sandbox.0.join("home");
    let workspace = sandbox.0.join("workspace");
    let base_settings = home.join(".gemini/antigravity-cli/settings.json");
    let mcp_cfg = home.join(".gemini/config/mcp_config.json");
    std::fs::create_dir_all(base_settings.parent().expect("parent")).expect("mkdir agy");
    std::fs::create_dir_all(mcp_cfg.parent().expect("parent")).expect("mkdir config");
    std::fs::create_dir_all(&workspace).expect("mkdir ws");

    std::fs::write(
        &base_settings,
        r#"{
  // existing user settings
  "model": "gemini-4-neon-high",
  "customModelsConfig": {
    "customModels": {
      "my-claude": {
        "apiProvider": "API_PROVIDER_ANTHROPIC",
        "modelName": "claude-sonnet-4-5"
      },
      "zenpie/stale": {
        "apiProvider": "API_PROVIDER_GOOGLE_GEMINI",
        "modelName": "stale"
      }
    }
  }
}
"#,
    )
    .expect("write settings.json");
    std::fs::write(
        &mcp_cfg,
        r#"{"mcpServers":{"sqlite-helper":{"command":"sqlite-mcp-server"}}}"#,
    )
    .expect("write mcp_config.json");

    let probe = Arc::new(
        FsLocalProbe::new(&home)
            .with_workspace(Some(workspace))
            .with_path_env(None),
    );
    let fx = WasmFixture::load_with_local_probe(
        Path::new(env!("CARGO_MANIFEST_DIR")),
        env!("CARGO_PKG_NAME"),
        probe,
    );

    // 1. detect 应发现原 settings.json 与 mcp_config.json 中的私有 MCP
    let detected = fx.agent("detect", json!({})).await.expect("detect");
    let configs = detected["configs"].as_array().expect("configs");
    assert!(configs.contains(&json!("~/.gemini/antigravity-cli/settings.json")));
    assert!(configs.contains(&json!("~/.gemini/config/mcp_config.json")));
    assert_eq!(detected["private_mcp_servers"], json!(["sqlite-helper"]));

    // 2. merge 模式携带用户自有 my-claude，不保留陈旧 zenpie/stale，也不改动原 settings.json
    let merge = fx
        .agent(
            "plan-sync",
            json!({
                "input": {
                    "scope": "global",
                    "mode": "merge",
                    "gateway": {
                        "base_url": "http://127.0.0.1:3625",
                        "api_key": "zpk_merge",
                        "models": ["deepseek/pro"]
                    }
                }
            }),
        )
        .await
        .expect("merge plan");
    assert!(
        merge["operations"]
            .as_array()
            .expect("ops")
            .iter()
            .all(|op| op["path"] != "~/.gemini/antigravity-cli/settings.json"),
        "绝不能写入用户原 settings.json"
    );
    let merge_doc = parse_zenpie_settings(&merge);
    assert_eq!(
        merge_doc["customModelsConfig"]["customModels"],
        json!({
            "my-claude": {
                "apiProvider": "API_PROVIDER_ANTHROPIC",
                "modelName": "claude-sonnet-4-5"
            },
            "zenpie/deepseek/pro": {
                "apiProvider": "API_PROVIDER_GOOGLE_GEMINI",
                "modelName": "deepseek/pro"
            }
        })
    );

    // 3. full_takeover 模式只保留 ZenPie 模型并整块接管 mcpServers
    let takeover = fx
        .agent(
            "plan-sync",
            json!({
                "input": {
                    "scope": "global",
                    "mode": "full_takeover",
                    "gateway": {
                        "base_url": "http://127.0.0.1:3625",
                        "api_key": "zpk_tk",
                        "models": ["deepseek/pro"]
                    }
                }
            }),
        )
        .await
        .expect("takeover plan");
    let tk_doc = parse_zenpie_settings(&takeover);
    assert_eq!(
        tk_doc["customModelsConfig"]["customModels"],
        json!({
            "zenpie/deepseek/pro": {
                "apiProvider": "API_PROVIDER_GOOGLE_GEMINI",
                "modelName": "deepseek/pro"
            }
        })
    );
    assert_eq!(
        takeover["operations"][1]["edits"][0]["keys"],
        json!(["mcpServers"])
    );

    // 4. 取消勾选 sync_models（保持 Agent 原有官方模型）时：
    //    - 若 zenpie-settings.json 尚不存在 -> 不生成多余删除操作；
    //    - 若 zenpie-settings.json 已存在 -> 删除该伴随文件并继续同步 MCP，原 settings.json 全程不改。
    let disable_absent = fx
        .agent(
            "plan-sync",
            json!({
                "input": {
                    "scope": "global",
                    "sync_models": false,
                    "gateway": {
                        "base_url": "http://127.0.0.1:3625",
                        "api_key": "zpk_mcp"
                    }
                }
            }),
        )
        .await
        .expect("disable models when absent");
    assert!(
        disable_absent["operations"]
            .as_array()
            .expect("ops")
            .iter()
            .all(|op| op["kind"] != "manage_owned_file")
    );

    let zenpie_settings = home.join(".gemini/antigravity-cli/zenpie-settings.json");
    std::fs::write(&zenpie_settings, "{\"modelProvider\":\"gemini\"}\n")
        .expect("write zenpie-settings.json");
    let disable_present = fx
        .agent(
            "plan-sync",
            json!({
                "input": {
                    "scope": "global",
                    "sync_models": false,
                    "gateway": {
                        "base_url": "http://127.0.0.1:3625",
                        "api_key": "zpk_mcp"
                    }
                }
            }),
        )
        .await
        .expect("disable models when present");
    let ops = disable_present["operations"].as_array().expect("ops");
    assert_eq!(
        ops[0],
        json!({
            "kind": "manage_owned_file",
            "path": "~/.gemini/antigravity-cli/zenpie-settings.json",
            "content": null
        })
    );
    assert_eq!(ops[1]["path"], "~/.gemini/config/mcp_config.json");
    assert!(
        ops.iter()
            .all(|op| op["path"] != "~/.gemini/antigravity-cli/settings.json")
    );
}
