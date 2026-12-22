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

fn assert_no_model_config_writes(ops: &[Value]) {
    for op in ops {
        assert_ne!(op["kind"], "keychain");
        let path = op["path"]
            .as_str()
            .or_else(|| op["target"].as_str())
            .unwrap_or("");
        assert!(
            !path.contains("antigravity-cli") || path.ends_with("zenpie-settings.json"),
            "不得写 antigravity-cli 配置：{path}"
        );
        if path.ends_with("zenpie-settings.json") {
            assert_eq!(op["kind"], "manage_owned_file");
            assert!(
                op["content"].is_null(),
                "zenpie-settings.json 只允许删除清理"
            );
        }
        assert!(!path.ends_with("settings.json") || path.ends_with("zenpie-settings.json"));
    }
}

#[tokio::test]
async fn stage4_agy_syncs_flat_mcp_gemini_and_skills_and_cleans_disabled_dimensions() {
    let fx = Fixture::new(&[]);
    let listed = zenpie_plugins_test_support::assert_agent_stage4_contract!(fx, "agy", "agent-agy");
    assert_eq!(listed[0]["label"], "Antigravity CLI");
    assert_eq!(listed[0]["probe_paths"], json!([]));
    assert_eq!(listed[0]["skills_dir"], "~/.gemini/config/skills");
    assert_eq!(listed[0]["progressive_skills"], json!(false));
    assert_eq!(
        listed[0]["rules_paths"],
        json!(["~/.gemini/config/GEMINI.md"])
    );
    assert_eq!(listed[0]["model_support"], json!("none"));
    assert_eq!(listed[0]["supports_mcp"], json!(true));
    assert_eq!(listed[0]["supports_reasoning_effort"], json!(false));
    assert_eq!(listed[0]["scopes"], json!(["global"]));
    assert!(listed[0].get("launch").is_none());
    assert_eq!(listed[0]["auth_delivery"]["kind"], "manual_override");
    let notice = listed[0]["auth_delivery"]["notice"]
        .as_str()
        .expect("notice");
    assert!(notice.contains("不支持模型接入"));

    let plan = fx
        .agent(
            "plan-sync",
            json!({
                "input": {
                    "scope": "global",
                    "gateway": {
                        "base_url": "http://127.0.0.1:3625",
                        "api_key": "zpk_agy_wasm",
                        "models": ["deepseek/pro"]
                    },
                    "rules": "Use ZenPie MCP.",
                    "skills": [{ "name": "pdf", "files": { "SKILL.md": "# pdf\n" } }],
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

    let ops = plan["operations"].as_array().expect("ops");
    assert_no_model_config_writes(ops);
    let mcp_op = ops
        .iter()
        .find(|op| op["kind"] == "edit_structured")
        .expect("mcp edit");
    assert_eq!(mcp_op["path"], "~/.gemini/config/mcp_config.json");
    assert_eq!(
        mcp_op["edits"][0]["value"],
        json!({
            "serverUrl": "http://127.0.0.1:3625/mcp",
            "headers": { "Authorization": "Bearer zpk_agy_wasm" }
        })
    );
    assert!(ops.iter().any(|op| {
        op["kind"] == "edit_managed_markdown"
            && op["path"] == "~/.gemini/config/GEMINI.md"
            && op["body"] == "Use ZenPie MCP."
    }));
    assert!(ops.iter().any(|op| {
        op["kind"] == "sync_skill"
            && op["name"] == "pdf"
            && op["target"] == "~/.gemini/config/skills"
    }));
    assert!(ops.iter().any(|op| {
        op["kind"] == "sync_skill"
            && op["name"] == "img-guide"
            && op["target"] == "~/.gemini/config/skills"
    }));
    assert!(ops.iter().all(|op| op["name"] != "zenpie-skills"));

    let unsync = fx
        .agent(
            "plan-unsync",
            json!({ "input": { "scope": "global", "skills": ["pdf"] } }),
        )
        .await
        .expect("plan-unsync");
    let uops = unsync["operations"].as_array().expect("unsync ops");
    assert_no_model_config_writes(uops);
    assert!(
        uops.iter()
            .any(|op| op["edits"] == json!([{ "keys": ["mcpServers", "zenpie"] }]))
    );
    assert!(uops.iter().any(|op| op["kind"] == "edit_managed_markdown"
        && op["path"] == "~/.gemini/config/GEMINI.md"
        && op["body"].is_null()));
}

#[tokio::test]
async fn stage4_agy_cleans_legacy_v004_files_and_removes_mcp_on_real_fs() {
    use std::path::Path;
    use std::sync::Arc;
    use zenpie_plugins_test_support::{FsLocalProbe, WasmFixture};

    let sandbox = TempSandbox::new("legacy-fs");
    let home = sandbox.0.join("home");
    let cfg_dir = home.join(".gemini/config");
    let agy_dir = home.join(".gemini/antigravity-cli");
    std::fs::create_dir_all(&cfg_dir).expect("mkdir config");
    std::fs::create_dir_all(&agy_dir).expect("mkdir antigravity-cli");
    std::fs::write(
        cfg_dir.join("mcp_config.json"),
        r#"{"mcpServers":{"zenpie":{"url":"http://old/mcp"},"mine":{"command":"npx"}}}"#,
    )
    .expect("write mcp_config.json");
    std::fs::write(
        agy_dir.join("zenpie-settings.json"),
        r#"{"modelProvider":"gemini"}"#,
    )
    .expect("write legacy zenpie-settings.json");
    let legacy_md = format!(
        "user preamble\n<!-- zenpie:begin owner=\"agent-agy\" sha256=\"{}\" -->\nold\n<!-- zenpie:end -->\nuser tail\n",
        zenpie_plugins_kit::sha256_hex(b"old\n")
    );
    std::fs::write(cfg_dir.join("AGENTS.md"), legacy_md).expect("write legacy AGENTS.md");

    let probe = Arc::new(
        FsLocalProbe::new(&home)
            .with_workspace(None)
            .with_path_env(None),
    );
    let fx = WasmFixture::load_with_local_probe(
        Path::new(env!("CARGO_MANIFEST_DIR")),
        env!("CARGO_PKG_NAME"),
        probe,
    );

    let detected = fx.agent("detect", json!({})).await.expect("detect");
    assert_eq!(detected["private_mcp_servers"], json!(["mine"]));

    let clean = fx
        .agent(
            "plan-sync",
            json!({
                "input": {
                    "scope": "global",
                    "sync_mcp": false,
                    "gateway": { "base_url": "http://127.0.0.1:3625" }
                }
            }),
        )
        .await
        .expect("plan-sync cleanup");
    let ops = clean["operations"].as_array().expect("ops");
    assert_no_model_config_writes(ops);
    assert!(ops.iter().any(|op| {
        op["kind"] == "edit_structured"
            && op["path"] == "~/.gemini/config/mcp_config.json"
            && op["edits"] == json!([{ "keys": ["mcpServers", "zenpie"] }])
    }));
    assert!(ops.iter().any(|op| {
        op["kind"] == "manage_owned_file"
            && op["path"] == "~/.gemini/antigravity-cli/zenpie-settings.json"
            && op["content"].is_null()
    }));
    assert!(ops.iter().any(|op| {
        op["kind"] == "manage_owned_file" && op["path"] == "~/.gemini/config/AGENTS.md"
    }));

    let empty_home_sandbox = TempSandbox::new("absent-fs");
    let empty_home = empty_home_sandbox.0.join("home");
    std::fs::create_dir_all(&empty_home).expect("mkdir empty home");
    let empty_probe = Arc::new(
        FsLocalProbe::new(&empty_home)
            .with_workspace(None)
            .with_path_env(None),
    );
    let fx_absent = WasmFixture::load_with_local_probe(
        Path::new(env!("CARGO_MANIFEST_DIR")),
        env!("CARGO_PKG_NAME"),
        empty_probe,
    );
    let plan_absent = fx_absent
        .agent(
            "plan-sync",
            json!({
                "input": {
                    "scope": "global",
                    "sync_mcp": false,
                    "gateway": { "base_url": "http://127.0.0.1:3625" }
                }
            }),
        )
        .await
        .expect("plan-sync absent files");
    let aops = plan_absent["operations"].as_array().expect("ops");
    assert!(aops.iter().all(|op| op["kind"] != "edit_structured"));
    assert!(aops.iter().all(|op| op["kind"] != "manage_owned_file"));
}
