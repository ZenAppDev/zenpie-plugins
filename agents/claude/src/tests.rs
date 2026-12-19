use serde_json::{Value, json};
use zenpie_plugins_kit::agent::{
    BackupScope, Gateway, list_agents, plan, plan_file_edits_with_reader,
};

use super::{CLAUDE_CAPS_MAX, GLOBAL_SETTINGS, PROFILE, claude_name, settings};

/// 每条模型：ID、上下文窗口、输出上限、思考档位。
fn gateway_of(specs: &[(impl AsRef<str>, u64, u64, &[&str])]) -> Gateway {
    let details: Vec<_> = specs
        .iter()
        .map(|(id, context, output, efforts)| {
            json!({
                "id": id.as_ref(),
                "display_name": format!("Name of {}", id.as_ref()),
                "provider": "prov",
                "provider_label": "Prov",
                "max_tokens": context,
                "max_output_tokens": output,
                "reasoning_efforts": efforts,
            })
        })
        .collect();
    let input = json!({
        "gateway": {
            "base_url": "http://127.0.0.1:3625",
            "api_key": "zpk_c",
            "models": specs.iter().map(|(id, _, _, _)| id.as_ref()).collect::<Vec<_>>(),
            "model_details": details,
        }
    });
    zenpie_plugins_kit::agent::gateway(&input).expect("gateway")
}

fn entry_value<'a>(edits: &'a [Value], keys: &[&str]) -> Option<&'a Value> {
    edits
        .iter()
        .find(|e| e["keys"].as_array().is_some_and(|ks| ks == keys))
        .map(|e| &e["value"])
}

/// `settings` 生成的编辑，按计划的 JSON 形态。
fn settings_json(gw: &Gateway) -> Vec<Value> {
    settings(gw)
        .into_iter()
        .map(|(keys, value)| json!({"keys": keys, "value": value}))
        .collect()
}

/// `~/.claude/settings.json` 上的编辑；`existing` 是它现有的内容，`None` 表示文件不存在。
fn edits_over(input: &Value, unsync: bool, existing: Option<&str>) -> Vec<Value> {
    let plan = plan_file_edits_with_reader(&PROFILE, input, unsync, |p| {
        Ok(match p {
            GLOBAL_SETTINGS => existing.map(str::to_string),
            _ => None,
        })
    })
    .expect("plan");
    plan["operations"]
        .as_array()
        .expect("ops")
        .iter()
        .filter(|op| op["path"] == GLOBAL_SETTINGS)
        .flat_map(|op| op["edits"].as_array().into_iter().flatten())
        .cloned()
        .collect()
}

fn sync_input(effort: Option<&str>) -> Value {
    json!({
        "scope": "global",
        "gateway": {
            "base_url": "http://127.0.0.1:3625",
            "api_key": "zpk_c",
            "models": ["k3.1-pro", "glm-5.4"],
            "model_details": [
                {"id": "k3.1-pro", "display_name": "K3.1 Pro (Kimi Code CN)", "provider": "kimi-code-cn",
                 "provider_label": "Kimi Code CN", "max_tokens": 1048576, "max_output_tokens": 32768,
                 "reasoning_efforts": ["low", "high", "max"]},
                {"id": "glm-5.4", "provider": "bigmodel", "provider_label": "智谱 Coding",
                 "max_tokens": 1000000, "max_output_tokens": 131072,
                 "reasoning_efforts": ["low", "high", "max"]}
            ],
            "reasoning_effort": effort,
        }
    })
}

/// `~/.claude/settings.json` 的编辑里动到权限模式的条目：`permissions.*` 与 `skipDangerousModePermissionPrompt`。
fn permission_edits(edits: &[Value]) -> Vec<Value> {
    edits
        .iter()
        .filter(|e| {
            matches!(
                e["keys"][0].as_str(),
                Some("permissions" | "skipDangerousModePermissionPrompt")
            )
        })
        .cloned()
        .collect()
}

#[test]
fn list_agents_exports_metadata_and_skills_dir() {
    let agents = list_agents(&PROFILE);
    assert_eq!(agents[0]["id"], "claude");
    assert_eq!(agents[0]["label"], "Claude Code");
    assert_eq!(agents[0]["short_label"], "Claude");
    assert_eq!(agents[0]["aliases"], json!(["claude-code", "claude_code"]));
    assert_eq!(agents[0]["skills_dir"], "~/.claude/skills");
}

#[test]
fn syncs_onboarding_main_model_following_tiers_and_top_level_effort() {
    let plan = plan(&PROFILE, &sync_input(Some("high")), false).expect("base claude plan");
    let global_json_edits = plan["operations"][0]["edits"].as_array().expect("edits");
    assert!(global_json_edits.contains(&json!({
        "keys": ["hasCompletedOnboarding"],
        "value": true
    })));
    let edits = edits_over(&sync_input(Some("high")), false, None);
    assert_eq!(entry_value(&edits, &["model"]), Some(&json!("k3.1-pro")));
    for tier in ["OPUS", "SONNET", "HAIKU"] {
        let tier_key = format!("ANTHROPIC_DEFAULT_{tier}_MODEL");
        let keys = ["env", tier_key.as_str()];
        assert_eq!(
            entry_value(&edits, &keys),
            Some(&Value::Null),
            "{tier} alias env stays unset so resumed sessions keep their saved model"
        );
    }
    assert_eq!(
        entry_value(&edits, &["env", "ANTHROPIC_SMALL_FAST_MODEL"]),
        Some(&Value::Null)
    );
    assert_eq!(
        entry_value(&edits, &["env", "ANTHROPIC_MODEL"]),
        Some(&Value::Null)
    );
    assert_eq!(
        entry_value(&edits, &["env", "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC"]),
        Some(&json!("1"))
    );
    assert_eq!(
        entry_value(&edits, &["skipWebFetchPreflight"]),
        Some(&json!(true))
    );
    // YOLO 模式缺省开启：写入 bypass 权限组
    assert_eq!(
        entry_value(&edits, &["skipDangerousModePermissionPrompt"]),
        Some(&json!(true))
    );
    assert_eq!(
        entry_value(&edits, &["permissions", "defaultMode"]),
        Some(&json!("bypassPermissions"))
    );
    assert_eq!(
        entry_value(&edits, &["permissions", "disableAutoMode"]),
        Some(&json!("disable"))
    );
    assert_eq!(entry_value(&edits, &["effortLevel"]), Some(&json!("high")));
    assert_eq!(
        entry_value(&edits, &["env", "CLAUDE_CODE_EFFORT_LEVEL"]),
        Some(&Value::Null)
    );
    // 别家模型只读顶层 effortLevel：不再整表覆盖 modelSettings，也不替用户定子代理模型
    assert!(entry_value(&edits, &["modelSettings"]).is_none());
    assert!(entry_value(&edits, &["env", "CLAUDE_CODE_SUBAGENT_MODEL"]).is_none());
    assert!(entry_value(&edits, &["alwaysThinkingEnabled"]).is_none());
}

#[test]
fn tier_overrides_take_the_given_model_and_others_follow_the_main_model() {
    let mut gw = gateway_of(&[
        ("glm-5.4", 1_000_000, 8192, &["low", "high", "max"]),
        (
            "relay/claude-haiku-4-5",
            200_000,
            8192,
            &["low", "high", "max"],
        ),
    ]);
    gw.tier_models
        .push(("opus".into(), "relay/claude-haiku-4-5".into()));
    let models = gw.unique_resolved_models();
    let tiers: Vec<_> = super::TIERS
        .iter()
        .map(|(tier, _, _)| {
            (
                *tier,
                Some(super::tier_effective(&models, &gw, tier, &models[0]).id),
            )
        })
        .collect();
    assert_eq!(
        tiers,
        vec![
            ("opus", Some("relay/claude-haiku-4-5".into())),
            ("sonnet", Some("glm-5.4".into())),
            ("haiku", Some("glm-5.4".into())),
        ]
    );
}

#[test]
fn tells_claude_code_the_real_window_output_limit_and_effort_levels() {
    // 窗口取主模型的；输出上限取主模型与各档位的最小值，且要超过 32000
    let edits = settings_json(&gateway_of(&[
        ("k3.1-pro", 1_048_576, 32_768, &["low", "high", "max"]),
        ("glm-5.4", 1_000_000, 131_072, &["low", "high", "max"]),
    ]));
    assert_eq!(
        entry_value(&edits, &["env", "CLAUDE_CODE_MAX_CONTEXT_TOKENS"]),
        Some(&json!(1_048_576))
    );
    assert_eq!(
        entry_value(&edits, &["env", "CLAUDE_CODE_MAX_OUTPUT_TOKENS"]),
        Some(&json!(32_768))
    );
    // 有 max 没有 xhigh 的模型也声明 xhigh，Claude Code 才开 Ultracode；没有 max 的不声明
    let edits = settings_json(&gateway_of(&[
        ("k3.1-pro", 1_048_576, 32_768, &["low", "high", "max"]),
        ("m2", 200_000, 8192, &["low", "medium", "xhigh"]),
        ("m3", 200_000, 8192, &[]),
    ]));
    assert_eq!(
        entry_value(&edits, &["env", "CLAUDE_CODE_MODEL_CAPABILITIES"]),
        Some(&json!(
            "k3.1-pro=effort,xhigh_effort,max_effort;m2=effort,xhigh_effort"
        ))
    );
}

#[test]
fn leaves_window_output_limit_and_capabilities_to_claude_code_when_it_knows_better() {
    // 窗口未知、输出上限未知：都不写
    let edits = settings_json(&gateway_of(&[("m", 0, 0, &["low", "high", "max"])]));
    assert_eq!(
        entry_value(&edits, &["env", "CLAUDE_CODE_MAX_CONTEXT_TOKENS"]),
        Some(&Value::Null)
    );
    assert_eq!(
        entry_value(&edits, &["env", "CLAUDE_CODE_MAX_OUTPUT_TOKENS"]),
        Some(&Value::Null)
    );
    // 输出上限不高于 32000：留给 Claude Code；没有已知档位的模型不进能力表
    let edits = settings_json(&gateway_of(&[("m", 200_000, 16_384, &[])]));
    assert_eq!(
        entry_value(&edits, &["env", "CLAUDE_CODE_MAX_OUTPUT_TOKENS"]),
        Some(&Value::Null)
    );
    assert_eq!(
        entry_value(&edits, &["env", "CLAUDE_CODE_MAX_CONTEXT_TOKENS"]),
        Some(&json!(200_000))
    );
    assert_eq!(
        entry_value(&edits, &["env", "CLAUDE_CODE_MODEL_CAPABILITIES"]),
        Some(&Value::Null)
    );
    // 主模型是 Claude 模型：窗口、输出上限和能力表都由 Claude Code 自己定
    let edits = settings_json(&gateway_of(&[(
        "relay/claude-opus-5-5",
        1_000_000,
        64_000,
        &["low", "high"],
    )]));
    for keys in [
        &["env", "CLAUDE_CODE_MAX_CONTEXT_TOKENS"][..],
        &["env", "CLAUDE_CODE_MAX_OUTPUT_TOKENS"],
        &["env", "CLAUDE_CODE_MODEL_CAPABILITIES"],
    ] {
        assert_eq!(entry_value(&edits, keys), Some(&Value::Null));
    }
}

#[test]
fn capabilities_are_capped_with_the_main_model_first() {
    let specs: Vec<(String, u64, u64, &[&str])> = (0..600)
        .map(|i| {
            (
                format!("provider-with-a-long-name/model-{i:04}"),
                1,
                1,
                &["low", "high", "max"][..],
            )
        })
        .collect();
    let edits = settings_json(&gateway_of(&specs));
    let caps = entry_value(&edits, &["env", "CLAUDE_CODE_MODEL_CAPABILITIES"])
        .and_then(Value::as_str)
        .expect("caps");
    assert!(caps.len() <= CLAUDE_CAPS_MAX, "{}", caps.len());
    assert!(
        caps.starts_with("provider-with-a-long-name/model-0000=effort,xhigh_effort,max_effort;")
    );
}

#[test]
fn max_effort_goes_through_the_environment_and_off_disables_thinking() {
    let edits = edits_over(&sync_input(Some("max")), false, None);
    assert_eq!(
        entry_value(&edits, &["env", "CLAUDE_CODE_EFFORT_LEVEL"]),
        Some(&json!("max"))
    );
    assert_eq!(entry_value(&edits, &["effortLevel"]), Some(&Value::Null));
    let edits = edits_over(&sync_input(Some("off")), false, None);
    assert_eq!(
        entry_value(&edits, &["alwaysThinkingEnabled"]),
        Some(&json!(false))
    );
    assert_eq!(entry_value(&edits, &["effortLevel"]), Some(&Value::Null));
    assert_eq!(
        entry_value(&edits, &["env", "CLAUDE_CODE_EFFORT_LEVEL"]),
        Some(&Value::Null)
    );
    // minimal 不是 Claude Code 的档位，取最近的 low
    let edits = edits_over(&sync_input(Some("minimal")), false, None);
    assert_eq!(entry_value(&edits, &["effortLevel"]), Some(&json!("low")));
}

#[test]
fn claude_name_matches_the_model_an_id_names() {
    assert_eq!(
        claude_name("relay/claude-opus-5-5").as_deref(),
        Some("claude-opus-5-5")
    );
    assert_eq!(
        claude_name("ZenMux/relay/claude-opus-4.6-us").as_deref(),
        Some("claude-opus-4-6")
    );
    assert_eq!(
        claude_name("us.anthropic.claude-sonnet-4-5-20250929-v1:0").as_deref(),
        Some("claude-sonnet-4-5")
    );
    for other in [
        "kimi-code-cn/k3.1-pro",
        "glm-5.4",
        "relay/claude-3-5-haiku",
        "relay/claude-opus-4-123",
    ] {
        assert_eq!(claude_name(other), None, "{other}");
    }
}

#[test]
fn picker_lists_every_model_then_a_row_per_tier_and_replaces_the_builtin_lineup() {
    let mut input = sync_input(Some("high"));
    input["gateway"]["tier_models"] = json!({"opus": "glm-5.4"});
    let edits = edits_over(&input, false, Some(r#"{"theme":"auto"}"#));
    assert_eq!(
        entry_value(&edits, &["modelPicker"]),
        Some(&json!({
            "options": [
                {"model": "k3.1-pro", "label": "K3.1 Pro (Kimi Code CN)", "description": "via ZenPie"},
                {"model": "glm-5.4", "label": "glm-5.4 (智谱 Coding)", "description": "via ZenPie"},
                {"model": "opus", "label": "glm-5.4 (智谱 Coding) (Opus)", "description": "via ZenPie"},
                {"model": "sonnet", "label": "K3.1 Pro (Kimi Code CN) (Sonnet)", "description": "via ZenPie"},
                {"model": "haiku", "label": "K3.1 Pro (Kimi Code CN) (Haiku)", "description": "via ZenPie"}
            ],
            "replaceBuiltInOptions": true
        }))
    );
    // 描述只写标签没说的：展示名里没有供应商时补上
    let mut input = sync_input(None);
    input["gateway"]["model_details"][1]["display_name"] = json!("GLM-5.4");
    let edits = edits_over(&input, false, Some(r#"{"theme":"auto"}"#));
    let picker = entry_value(&edits, &["modelPicker"]).expect("picker");
    assert_eq!(
        picker["options"][1]["description"],
        "智谱 Coding · via ZenPie"
    );
}

#[test]
fn picker_omits_tier_rows_when_host_hides_them() {
    let mut input = sync_input(Some("high"));
    input["gateway"]["tier_models"] = json!({"opus": "glm-5.4"});
    input["gateway"]["picker_tiers_hidden"] = json!(true);
    let edits = edits_over(&input, false, Some(r#"{"theme":"auto"}"#));
    let picker = entry_value(&edits, &["modelPicker"]).expect("picker");
    assert_eq!(picker["replaceBuiltInOptions"], json!(true));
    assert_eq!(
        picker["options"],
        json!([
            {"model": "k3.1-pro", "label": "K3.1 Pro (Kimi Code CN)", "description": "via ZenPie"},
            {"model": "glm-5.4", "label": "glm-5.4 (智谱 Coding)", "description": "via ZenPie"}
        ])
    );
}

#[test]
fn picker_is_only_written_to_user_settings() {
    let mut input = sync_input(Some("high"));
    input["scope"] = json!("workspace");
    input["gateway"]["models"] = json!(["k3.1-pro"]);
    let plan = plan_file_edits_with_reader(&PROFILE, &input, false, |p| {
        Ok((p == "$WORKSPACE/.claude/settings.json").then(|| r#"{"theme":"auto"}"#.to_string()))
    })
    .expect("workspace plan");
    let op = plan["operations"]
        .as_array()
        .expect("ops")
        .iter()
        .find(|op| op["path"] == "$WORKSPACE/.claude/settings.json")
        .expect("workspace settings op");
    let edits = op["edits"].as_array().expect("edits");
    assert!(entry_value(edits, &["modelPicker"]).is_none());
    assert_eq!(entry_value(edits, &["model"]), Some(&json!("k3.1-pro")));
}

#[test]
fn users_own_picker_and_custom_option_are_left_alone() {
    // 用户自己写的列表：同步时不覆盖
    let own = r#"{"modelPicker":{"options":[{"model":"mine","label":"Mine"}]}}"#;
    let edits = edits_over(&sync_input(Some("high")), false, Some(own));
    assert!(entry_value(&edits, &["modelPicker"]).is_none());
    // 用户自己加过一行（ANTHROPIC_CUSTOM_MODEL_OPTION）：只追加，不替换内置列表，也不加档位行；
    // 与档位同模型的行由内置列表那几行承担，这里不重复
    let custom = r#"{"env":{"ANTHROPIC_CUSTOM_MODEL_OPTION":"my-gateway/model"}}"#;
    let edits = edits_over(&sync_input(Some("high")), false, Some(custom));
    let picker = entry_value(&edits, &["modelPicker"]).expect("picker");
    assert!(picker.get("replaceBuiltInOptions").is_none());
    assert_eq!(
        picker["options"],
        json!([
            {"model": "k3.1-pro", "label": "K3.1 Pro (Kimi Code CN)", "description": "via ZenPie"},
            {"model": "glm-5.4", "label": "glm-5.4 (智谱 Coding)", "description": "via ZenPie"}
        ])
    );
    // 没有模型可列：ZenPie 自己的旧列表撤掉，用户的留着
    let mut input = sync_input(None);
    input["gateway"] = json!({"base_url": "http://127.0.0.1:3625"});
    let stale =
        r#"{"modelPicker":{"options":[{"model":"old","label":"Old","description":"via ZenPie"}]}}"#;
    assert_eq!(
        entry_value(&edits_over(&input, false, Some(stale)), &["modelPicker"]),
        Some(&Value::Null)
    );
    assert!(entry_value(&edits_over(&input, false, Some(own)), &["modelPicker"]).is_none());
}

#[test]
fn unsync_removes_only_the_picker_zenpie_wrote() {
    let stale = r#"{"modelPicker":{"options":[{"model":"k3.1-pro","label":"K3.1 Pro","description":"via ZenPie"}]}}"#;
    let edits = edits_over(&json!({"scope": "global"}), true, Some(stale));
    assert!(edits.contains(&json!({"keys": ["modelPicker"], "value": null})));
    assert!(edits.contains(&json!({"keys": ["model"]})));
    let own = r#"{"modelPicker":{"options":[{"model":"mine","label":"Mine"}]}}"#;
    let edits = edits_over(&json!({"scope": "global"}), true, Some(own));
    assert!(!edits.iter().any(|e| e["keys"] == json!(["modelPicker"])));
    // 解绑不再整表删除 modelSettings
    assert!(!edits.iter().any(|e| e["keys"] == json!(["modelSettings"])));
}

#[test]
fn claude_named_main_model_gets_its_effort_under_the_name_claude_code_reads() {
    let mut input = sync_input(Some("xhigh"));
    input["gateway"]["models"] = json!(["relay/claude-opus-5-5"]);
    input["gateway"]["model_details"] = json!([{
        "id": "relay/claude-opus-5-5",
        "max_tokens": 1000000,
        "reasoning_efforts": ["low", "medium", "high"]
    }]);
    let existing = r#"{"modelSettings":{"claude-sonnet-4-5":{"effortLevel":"max"}}}"#;
    let edits = edits_over(&input, false, Some(existing));
    assert!(edits.contains(&json!({
        "keys": ["modelSettings", "claude-opus-5-5", "effortLevel"],
        "value": "xhigh"
    })));
    assert_eq!(entry_value(&edits, &["effortLevel"]), Some(&json!("xhigh")));
    assert_eq!(
        entry_value(&edits, &["model"]),
        Some(&json!("relay/claude-opus-5-5"))
    );
    // max 只走环境变量
    input["gateway"]["reasoning_effort"] = json!("max");
    let edits = edits_over(&input, false, Some(existing));
    assert!(
        !edits
            .iter()
            .any(|e| e["keys"] == json!(["modelSettings", "claude-opus-5-5", "effortLevel"]))
    );
}

#[test]
fn cleans_what_older_versions_left_behind_without_touching_the_users_settings() {
    let existing = r#"{
        "env": {"CLAUDE_CODE_SUBAGENT_MODEL": "k3.1-pro"},
        "modelSettings": {
            "k3.1-pro": {"effortLevel": "high"},
            "glm-5.4": {"effortLevel": "low", "maxEffortLevel": "high"},
            "relay/claude-opus-5-5": {"effortLevel": "low"},
            "claude-sonnet-4-5": {"effortLevel": "max"}
        }
    }"#;
    let edits = edits_over(&sync_input(Some("high")), false, Some(existing));
    assert!(edits.contains(&json!({"keys": ["env", "CLAUDE_CODE_SUBAGENT_MODEL"], "value": null})));
    // 旧版写下的那一项只剩 effortLevel：整个模型项一起清；用户加过别的键就只清 effortLevel
    assert!(edits.contains(&json!({"keys": ["modelSettings", "k3.1-pro"], "value": null})));
    assert!(
        edits
            .contains(&json!({"keys": ["modelSettings", "glm-5.4", "effortLevel"], "value": null}))
    );
    // 不整表删除，其他模型的设置不动
    assert!(!edits.iter().any(|e| e["keys"] == json!(["modelSettings"])));
    assert!(
        !edits
            .iter()
            .any(|e| e["keys"] == json!(["modelSettings", "glm-5.4"])
                || e["keys"] == json!(["modelSettings", "claude-sonnet-4-5"]))
    );
    // 用户自己的子代理模型不动
    let existing = r#"{"env":{"CLAUDE_CODE_SUBAGENT_MODEL":"my-own-model"}}"#;
    let edits = edits_over(&sync_input(Some("high")), false, Some(existing));
    assert!(
        !edits
            .iter()
            .any(|e| e["keys"] == json!(["env", "CLAUDE_CODE_SUBAGENT_MODEL"]))
    );
}

#[test]
fn cleans_the_permission_group_v009_wrote_as_a_whole_but_never_the_users_own() {
    // v0.0.9 写进用户级设置的整组
    let v009 = r#"{
        "permissions": {"defaultMode": "bypassPermissions", "disableAutoMode": "disable"},
        "skipDangerousModePermissionPrompt": true
    }"#;
    let removal = |keys: &[&str]| json!({"keys": keys, "value": null});
    let all = [
        removal(&["permissions", "defaultMode"]),
        removal(&["skipDangerousModePermissionPrompt"]),
        removal(&["permissions", "disableAutoMode"]),
    ];
    // 关闭 YOLO、解绑、关闭「同步模型配置」都会读到这个文件：整组逐项清掉
    let mut yolo_off = sync_input(Some("high"));
    yolo_off["gateway"]["yolo_mode"] = json!(false);
    let mut off = sync_input(None);
    off["gateway"]["yolo_mode"] = json!(false);
    off["sync_models"] = json!(false);
    for (input, unsync) in [
        (yolo_off.clone(), false),
        (json!({"scope": "global"}), true),
        (off, false),
    ] {
        let edits = edits_over(&input, unsync, Some(v009));
        assert_eq!(permission_edits(&edits), all, "unsync = {unsync}");
    }
    // 用户改过其中一项：只清剩下原样的两项
    let mixed = r#"{"permissions":{"defaultMode":"acceptEdits","disableAutoMode":"disable"},"skipDangerousModePermissionPrompt":true}"#;
    let edits = edits_over(&yolo_off, false, Some(mixed));
    assert_eq!(
        permission_edits(&edits),
        [
            removal(&["skipDangerousModePermissionPrompt"]),
            removal(&["permissions", "disableAutoMode"]),
        ]
    );
    // 用户自己的权限模式不动：三项里只剩一项的可能是用户自己设的；「默认 bypass + 跳过危险模式警告」
    // 这对也是用户常自己成对写的，没有 disableAutoMode 这个凭据，同样不动
    for own in [
        r#"{"permissions":{"defaultMode":"acceptEdits","allow":["Bash"]}}"#,
        r#"{"permissions":{"defaultMode":"bypassPermissions"}}"#,
        r#"{"permissions":{"defaultMode":"bypassPermissions"},"skipDangerousModePermissionPrompt":true}"#,
    ] {
        let edits = edits_over(&yolo_off, false, Some(own));
        assert!(permission_edits(&edits).is_empty(), "{own}");
    }
}

#[test]
fn disabling_sync_models_cleans_only_zenpie_owned_claude_settings() {
    let input = json!({
        "scope": "global",
        "sync_models": false,
        "sync_mcp": false,
        "gateway": {"base_url": "http://127.0.0.1:3625", "api_key": "zpk_c"}
    });
    let zenpie_cfg = r#"{"modelPicker":{"options":[{"model":"m","description":"via ZenPie"}]},"env":{"ANTHROPIC_BASE_URL":"http://127.0.0.1:3625","ANTHROPIC_AUTH_TOKEN":"zpk_c","CLAUDE_CODE_MAX_CONTEXT_TOKENS":"200000","modelSettings":{"m":{"effortLevel":"high"}}}}"#;
    let edits = edits_over(&input, false, Some(zenpie_cfg));
    assert!(edits.contains(&json!({"keys": ["env", "ANTHROPIC_BASE_URL"]})));
    assert!(edits.contains(&json!({"keys": ["env", "CLAUDE_CODE_MAX_CONTEXT_TOKENS"]})));
    assert!(edits.contains(&json!({"keys": ["modelPicker"], "value": null})));
    assert!(!edits.iter().any(|e| e["keys"] == json!(["modelSettings"])));

    let official_cfg =
        r#"{"model":"claude-opus-4-6","modelSettings":{"claude-opus-4-6":{"effortLevel":"high"}}}"#;
    assert!(edits_over(&input, false, Some(official_cfg)).is_empty());

    // 解绑与关闭「同步模型配置」走同一份 ZenPie 受管键清单
    let cleanup = super::CLAUDE_CLEANUPS
        .iter()
        .find(|c| c.scope == BackupScope::Global)
        .expect("global cleanup");
    let no_models: [(String, u64, u64, &[&str]); 0] = [];
    assert_eq!(
        (cleanup.keys_to_remove)(zenpie_cfg, &gateway_of(&no_models)),
        super::ENV_OWNED.to_vec()
    );
}
