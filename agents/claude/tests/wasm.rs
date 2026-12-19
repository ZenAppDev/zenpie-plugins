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

    let sync_input = json!({
        "scope": "global",
        "mode": "full_takeover",
        "gateway": {
            "base_url": "http://127.0.0.1:3625",
            "api_key": "zpk_claude_wasm",
            "models": ["kimi-k3", "glm-5.4"],
            "model_details": [
                {"id": "kimi-k3", "display_name": "Kimi K3", "provider": "kimi-code-cn",
                 "provider_label": "Kimi Code CN", "max_tokens": 1048576, "max_output_tokens": 32768,
                 "reasoning_efforts": ["low", "high", "max"]},
                {"id": "glm-5.4", "provider": "bigmodel", "provider_label": "智谱 Coding",
                 "max_tokens": 1000000, "max_output_tokens": 131072,
                 "reasoning_efforts": ["low", "high", "max"]}
            ],
            "reasoning_effort": "high"
        }
    });

    let plan = fx
        .agent("plan-sync", json!({"input": sync_input}))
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
    let edits = ops[1]["edits"].as_array().expect("edits");
    for expected in [
        json!({"keys": ["model"], "value": "kimi-k3"}),
        json!({"keys": ["effortLevel"], "value": "high"}),
        json!({"keys": ["env", "CLAUDE_CODE_EFFORT_LEVEL"], "value": null}),
        json!({"keys": ["env", "ANTHROPIC_DEFAULT_HAIKU_MODEL"], "value": null}),
        json!({"keys": ["env", "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC"], "value": "1"}),
        json!({"keys": ["env", "CLAUDE_CODE_AUTO_MODE_SERVER"], "value": null}),
        json!({"keys": ["skipWebFetchPreflight"], "value": true}),
        json!({"keys": ["env", "CLAUDE_CODE_MAX_CONTEXT_TOKENS"], "value": 1048576}),
        json!({"keys": ["env", "CLAUDE_CODE_MAX_OUTPUT_TOKENS"], "value": 32768}),
        json!({"keys": ["env", "CLAUDE_CODE_MODEL_CAPABILITIES"],
               "value": "kimi-k3=effort,xhigh_effort,max_effort;glm-5.4=effort,xhigh_effort,max_effort"}),
        json!({"keys": ["env", "ANTHROPIC_API_KEY"], "value": null}),
    ] {
        assert!(edits.contains(&expected), "missing {expected}");
    }
    // 别家模型只读顶层 effortLevel：不整表覆盖 modelSettings，不替用户定子代理模型
    for own_key in ["modelSettings", "CLAUDE_CODE_SUBAGENT_MODEL"] {
        assert!(
            !edits
                .iter()
                .any(|e| e["keys"] == json!([own_key]) || e["keys"] == json!(["env", own_key])),
            "{own_key} must not be written"
        );
    }
    for expected in [
        json!({"keys": ["skipDangerousModePermissionPrompt"], "value": true}),
        json!({"keys": ["permissions", "defaultMode"], "value": "bypassPermissions"}),
        json!({"keys": ["permissions", "disableAutoMode"], "value": "disable"}),
    ] {
        assert!(edits.contains(&expected), "missing {expected}");
    }
    // 用户级设置文件还不存在：读不到现状，modelPicker 留到能读文件时再写
    assert!(!edits.iter().any(|e| e["keys"] == json!(["modelPicker"])));

    let max_plan = fx
        .agent(
            "plan-sync",
            json!({
                "input": {
                    "scope": "global",
                    "gateway": {
                        "base_url": "http://127.0.0.1:3625",
                        "models": ["kimi-k3"],
                        "reasoning_effort": "max"
                    }
                }
            }),
        )
        .await
        .expect("max plan");
    let max_edits = max_plan["operations"][1]["edits"]
        .as_array()
        .expect("edits");
    assert!(
        max_edits.contains(&json!({"keys": ["env", "CLAUDE_CODE_EFFORT_LEVEL"], "value": "max"}))
    );
    assert!(max_edits.contains(&json!({"keys": ["effortLevel"], "value": null})));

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
    let unsync_edits = unsync_ops[1]["edits"].as_array().expect("edits");
    assert!(unsync_edits.contains(&json!({"keys": ["model"]})));
    assert!(unsync_edits.contains(&json!({"keys": ["env", "CLAUDE_CODE_MAX_CONTEXT_TOKENS"]})));
    // 解绑不再整表删除 modelSettings，也不动用户的子代理模型
    assert!(
        !unsync_edits
            .iter()
            .any(|e| e["keys"] == json!(["modelSettings"]))
    );
    assert!(
        !unsync_edits
            .iter()
            .any(|e| e["keys"] == json!(["env", "CLAUDE_CODE_SUBAGENT_MODEL"]))
    );
}

struct TempSandbox(std::path::PathBuf);

impl TempSandbox {
    fn new(tag: &str) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "zenpie-agent-claude-{tag}-{}-{n}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create sandbox dir");
        Self(dir)
    }
}

impl Drop for TempSandbox {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// 以 `existing` 为 `~/.claude/settings.json` 的现有内容加载插件，返回它与 `plan-*` 的调用结果。
async fn plan_over(
    tag: &str,
    existing: &str,
    function: &str,
    input: serde_json::Value,
) -> (TempSandbox, serde_json::Value) {
    use std::path::Path;
    use std::sync::Arc;
    use zenpie_plugins_test_support::{FsLocalProbe, WasmFixture};

    let sandbox = TempSandbox::new(tag);
    let home = sandbox.0.join("home");
    let settings = home.join(".claude/settings.json");
    std::fs::create_dir_all(settings.parent().expect("parent")).expect("mkdir home");
    std::fs::write(&settings, existing).expect("write settings");
    let probe = Arc::new(FsLocalProbe::new(&home).with_path_env(None));
    let fx = WasmFixture::load_with_local_probe(
        Path::new(env!("CARGO_MANIFEST_DIR")),
        env!("CARGO_PKG_NAME"),
        probe,
    );
    let plan = fx
        .agent(function, json!({"input": input}))
        .await
        .expect(function);
    (sandbox, plan)
}

fn picker_edit(plan: &serde_json::Value) -> Option<&serde_json::Value> {
    plan["operations"]
        .as_array()
        .expect("ops")
        .iter()
        .filter(|op| op["path"] == "~/.claude/settings.json")
        .flat_map(|op| op["edits"].as_array().into_iter().flatten())
        .find(|e| e["keys"] == json!(["modelPicker"]))
        .map(|e| &e["value"])
}

fn sync_input() -> serde_json::Value {
    json!({
        "scope": "global",
        "gateway": {
            "base_url": "http://127.0.0.1:3625",
            "api_key": "zpk_claude_wasm",
            "models": ["kimi-k3", "glm-5.4"],
            "model_details": [
                {"id": "kimi-k3", "display_name": "Kimi K3", "provider": "kimi-code-cn",
                 "provider_label": "Kimi Code CN", "reasoning_efforts": ["low", "high", "max"]},
                {"id": "glm-5.4", "provider": "bigmodel", "provider_label": "智谱 Coding",
                 "reasoning_efforts": ["low", "high", "max"]}
            ],
            "reasoning_effort": "high"
        }
    })
}

/// `~/.claude/settings.json` 上动到权限模式的编辑：`permissions.*` 与 `skipDangerousModePermissionPrompt`。
fn permission_edits(plan: &serde_json::Value) -> Vec<serde_json::Value> {
    plan["operations"]
        .as_array()
        .expect("ops")
        .iter()
        .filter(|op| op["path"] == "~/.claude/settings.json")
        .flat_map(|op| op["edits"].as_array().into_iter().flatten())
        .filter(|e| {
            matches!(
                e["keys"][0].as_str(),
                Some("permissions" | "skipDangerousModePermissionPrompt")
            )
        })
        .cloned()
        .collect()
}

#[tokio::test]
async fn stage4_claude_model_picker_is_written_from_and_checked_against_the_real_settings_file() {
    // 1. 用户级设置已存在：把网关模型和档位行列进 /model，替换内置列表
    let (_sandbox, plan) =
        plan_over("picker", r#"{"theme":"auto"}"#, "plan-sync", sync_input()).await;
    assert_eq!(
        picker_edit(&plan),
        Some(&json!({
            "options": [
                {"model": "kimi-k3", "label": "Kimi K3", "description": "Kimi Code CN · via ZenPie"},
                {"model": "glm-5.4", "label": "glm-5.4 (智谱 Coding)", "description": "via ZenPie"}
            ],
            "replaceBuiltInOptions": true
        }))
    );

    // 2. 用户自己写的 /model 列表不动；解绑也只删 ZenPie 写的那张
    let own = r#"{"modelPicker":{"options":[{"model":"mine","label":"Mine"}]}}"#;
    let (_sandbox, plan) = plan_over("own-picker", own, "plan-sync", sync_input()).await;
    assert!(picker_edit(&plan).is_none());
    let (_sandbox, plan) = plan_over(
        "own-picker-unsync",
        own,
        "plan-unsync",
        json!({"scope": "global"}),
    )
    .await;
    assert!(picker_edit(&plan).is_none());
    let ours = r#"{"modelPicker":{"options":[{"model":"kimi-k3","description":"via ZenPie"}]}}"#;
    let (_sandbox, plan) = plan_over(
        "own-picker-unsync",
        ours,
        "plan-unsync",
        json!({"scope": "global"}),
    )
    .await;
    assert_eq!(picker_edit(&plan), Some(&serde_json::Value::Null));

    // 3. 旧版留下的 CLAUDE_CODE_SUBAGENT_MODEL 与 modelSettings.<模型> 被逐项清掉
    let legacy = r#"{
        "env": {"CLAUDE_CODE_SUBAGENT_MODEL": "kimi-k3"},
        "modelSettings": {"kimi-k3": {"effortLevel": "high"}, "claude-opus-4-6": {"effortLevel": "low"}}
    }"#;
    let (_sandbox, plan) = plan_over("legacy", legacy, "plan-sync", sync_input()).await;
    let edits: Vec<serde_json::Value> = plan["operations"]
        .as_array()
        .expect("ops")
        .iter()
        .filter(|op| op["path"] == "~/.claude/settings.json")
        .flat_map(|op| op["edits"].as_array().into_iter().flatten())
        .cloned()
        .collect();
    assert!(edits.contains(&json!({"keys": ["env", "CLAUDE_CODE_SUBAGENT_MODEL"], "value": null})));
    assert!(edits.contains(&json!({"keys": ["modelSettings", "kimi-k3"], "value": null})));
    assert!(!edits.iter().any(|e| e["keys"] == json!(["modelSettings"])
        || e["keys"] == json!(["modelSettings", "claude-opus-4-6"])));
}

#[tokio::test]
async fn stage4_claude_cleans_the_permission_group_v009_wrote_from_the_real_settings_file() {
    // v0.0.9 写进用户级设置的整组：同步与解绑都读到真实文件，逐项清掉，permissions 下的其他键不动
    let v009 = r#"{
        "permissions": {"defaultMode": "bypassPermissions", "disableAutoMode": "disable", "allow": ["Bash"]},
        "skipDangerousModePermissionPrompt": true
    }"#;
    let removal = |keys: &[&str]| json!({"keys": keys, "value": null});
    let all = [
        removal(&["permissions", "defaultMode"]),
        removal(&["skipDangerousModePermissionPrompt"]),
        removal(&["permissions", "disableAutoMode"]),
    ];
    let mut yolo_off = sync_input();
    yolo_off["gateway"]["yolo_mode"] = json!(false);
    for (function, input) in [
        ("plan-sync", yolo_off.clone()),
        ("plan-unsync", json!({"scope": "global"})),
    ] {
        let (_sandbox, plan) = plan_over("v009", v009, function, input).await;
        assert_eq!(permission_edits(&plan), all, "{function}");
    }
    // 用户自己的权限模式不动：「默认 bypass + 跳过危险模式警告」也是用户常自己成对写的，
    // 没有 disableAutoMode 这个凭据，同样不动
    for (tag, own) in [
        (
            "own-permissions",
            r#"{"permissions":{"defaultMode":"acceptEdits","allow":["Bash"]}}"#,
        ),
        (
            "own-bypass-pair",
            r#"{"permissions":{"defaultMode":"bypassPermissions"},"skipDangerousModePermissionPrompt":true}"#,
        ),
    ] {
        let (_sandbox, plan) = plan_over(tag, own, "plan-sync", yolo_off.clone()).await;
        assert!(permission_edits(&plan).is_empty(), "{tag}");
    }
    // 关闭 YOLO 后默认同步会重新写入整组
    let (_sandbox, plan) = plan_over("yolo-on", v009, "plan-sync", sync_input()).await;
    assert_eq!(
        permission_edits(&plan),
        [
            json!({"keys": ["skipDangerousModePermissionPrompt"], "value": true}),
            json!({"keys": ["permissions", "defaultMode"], "value": "bypassPermissions"}),
            json!({"keys": ["permissions", "disableAutoMode"], "value": "disable"}),
        ]
    );
}
