use super::*;

fn entries(gw: &Gateway) -> Vec<Entry> {
    let mut v = vec![entry(&["mcp", "zenpie", "url"], json!(gw.mcp))];
    if let Some(b) = gw.bearer() {
        v.push(entry(&["mcp", "zenpie", "auth"], json!(b)));
    }
    v
}

static P: Profile = Profile {
    plugin_id: "agent-x",
    agent_id: "x",
    label: "X Tool",
    short_label: Some("XT"),
    aliases: &["x-tool", "x_tool"],
    binary: "x",
    global: Scope {
        structured: &[Structured {
            path: "~/.x/config.toml",
            format: "toml",
            entries,
            owned: &[&["mcp", "zenpie"]],
        }],
        rules: Some("~/.x/AGENTS.md"),
        skills: Some("~/.x/skills"),
    },
    workspace: None,
    ..Profile::DEFAULTS
};

#[test]
fn sync_plan_covers_config_rules_and_skills() {
    let input = json!({
        "gateway": {"base_url": "http://127.0.0.1:3625/", "api_key": "k"},
        "rules": "r",
        "skills": [{"name": "pdf", "files": {"SKILL.md": "# pdf"}}],
        "remove_skills": ["old"],
    });
    let plan = plan(&P, &input, false).expect("plan");
    assert_eq!(plan["agent"], "agent-x");
    let ops = plan["operations"].as_array().expect("ops");
    assert_eq!(ops[0]["edits"][0]["value"], "http://127.0.0.1:3625/mcp");
    assert_eq!(ops[0]["edits"][1]["value"], "Bearer k");
    assert_eq!(ops[1]["body"], "r");
    assert_eq!(ops[2]["files"]["SKILL.md"], "# pdf");
    assert_eq!(ops[3]["name"], "old");
    assert!(ops[3]["files"].as_object().expect("files").is_empty());
}

#[test]
fn unsync_removes_owned_keys_blocks_and_skills() {
    let plan = plan(&P, &json!({"skills": ["pdf"]}), true).expect("plan");
    let ops = plan["operations"].as_array().expect("ops");
    assert_eq!(ops[0]["edits"][0], json!({"keys": ["mcp", "zenpie"]}));
    assert!(ops[1]["body"].is_null());
    assert_eq!(ops[2]["name"], "pdf");
}

#[test]
fn whitelist_matching() {
    let e = vec![
        "~/.x/config.toml".to_string(),
        "$HOME/.x/skills/**".to_string(),
    ];
    assert!(path_allowed("$HOME/.x/config.toml", &e));
    assert!(path_allowed("~/.x/skills/a/SKILL.md", &e));
    assert!(!path_allowed("~/.x/skills", &e));
    assert!(!path_allowed("~/.x/other", &e));
    let m = "id = \"agent-x\"\nagent_paths = [\n  \"~/.x/config.toml\",\n  \"~/.x/AGENTS.md\",\n  \"~/.x/skills/**\",\n]\n";
    self_check(&P, m).expect("self check");
    assert!(self_check(&P, "id = \"agent-y\"\n").is_err());
}

#[test]
fn rejects_bad_input() {
    for input in [
        json!({}),
        json!({"gateway": {"base_url": "file:///etc"}}),
        json!({"gateway": {"base_url": "http://a"}, "scope": "workspace"}),
        json!({"gateway": {"base_url": "http://a"}, "skills": [{"name": "a", "files": {}}]}),
        json!({"gateway": {"base_url": "http://a"}, "rules": 1}),
    ] {
        assert!(plan(&P, &input, false).is_err(), "{input}");
    }
    let plan = plan(&P, &json!({"gateway": {"base_url": "http://a"}}), false).expect("ok");
    assert_eq!(plan["operations"].as_array().map(Vec::len), Some(2));
    assert_eq!(plan["operations"][1]["kind"], "edit_managed_markdown");
    assert!(plan["operations"][1]["body"].is_null());
}

#[test]
fn full_takeover_replaces_rules_and_prunes_only_scoped_skill_files() {
    let input = json!({
        "mode": "full_takeover",
        "gateway": {"base_url": "http://127.0.0.1:3625"},
        "rules": "# Takeover\r\nRule 1",
        "prune_files": [
            "~/.x/skills/private-a/SKILL.md",
            "~/.x/skills/../escape.md",
            "~/.other/secret.md"
        ]
    });
    let p = plan(&P, &input, false).expect("takeover plan");
    let ops = p["operations"].as_array().expect("ops");
    assert_eq!(ops[1]["kind"], "manage_owned_file");
    assert_eq!(ops[1]["path"], "~/.x/AGENTS.md");
    assert_eq!(ops[1]["content"], "# Takeover\nRule 1\n");
    assert_eq!(ops.len(), 3);
    assert_eq!(ops[2]["kind"], "manage_owned_file");
    assert_eq!(ops[2]["path"], "~/.x/skills/private-a/SKILL.md");
    assert!(ops[2]["content"].is_null());
}

#[test]
fn list_agents_exports_skills_dir_short_label_and_aliases() {
    let listed = list_agents(&P);
    assert_eq!(
        listed,
        json!([{
            "id": "x",
            "label": "X Tool",
            "short_label": "XT",
            "aliases": ["x-tool", "x_tool"],
            "binary": "x",
            "probe_paths": [],
            "scopes": ["global"],
            "skills": true,
            "skills_dir": "~/.x/skills",
            "progressive_skills": true,
            "rules_paths": ["~/.x/AGENTS.md"],
            "model_support": "sync",
            "supports_mcp": true,
            "supports_reasoning_effort": false,
        }])
    );
}

#[test]
fn list_agents_falls_back_cleanly_with_defaults_and_sanitizes_metadata() {
    // 使用 ..Profile::DEFAULTS 仅填写基础字段：short_label 回退 label，aliases 为空，skills_dir 为 null
    let minimal = Profile {
        plugin_id: "agent-min",
        agent_id: "min",
        label: "Minimal Agent",
        binary: "min",
        ..Profile::DEFAULTS
    };
    let listed = list_agents(&minimal);
    assert_eq!(listed[0]["id"], "min");
    assert_eq!(listed[0]["label"], "Minimal Agent");
    assert_eq!(listed[0]["short_label"], "Minimal Agent");
    assert_eq!(listed[0]["aliases"], json!([]));
    assert_eq!(listed[0]["skills"], false);
    assert!(listed[0]["skills_dir"].is_null());

    // 空白 short_label 回退 label；aliases 去除空白、自身 id 与大小写重复项
    let noisy = Profile {
        plugin_id: "agent-noisy",
        agent_id: "omp",
        label: "Oh My Pi",
        short_label: Some("   "),
        aliases: &["", "  ", "OMP", " oh-my-pi ", "OH-MY-PI", "oh_my_pi"],
        binary: "omp",
        global: Scope {
            structured: &[],
            rules: None,
            skills: Some("~/.omp/agent/skills"),
        },
        workspace: Some(Scope {
            structured: &[],
            rules: None,
            skills: None,
        }),
        ..Profile::DEFAULTS
    };
    let listed_noisy = list_agents(&noisy);
    assert_eq!(listed_noisy[0]["short_label"], "Oh My Pi");
    assert_eq!(listed_noisy[0]["aliases"], json!(["oh-my-pi", "oh_my_pi"]));
    assert_eq!(listed_noisy[0]["skills"], true);
    assert_eq!(listed_noisy[0]["skills_dir"], "~/.omp/agent/skills");
    assert_eq!(listed_noisy[0]["scopes"], json!(["global", "workspace"]));
}

#[test]
fn resolved_models_falls_back_to_legacy_models_and_enriches_from_model_details() {
    let legacy = gateway(&json!({
        "gateway": {
            "base_url": "http://127.0.0.1:3625",
            "models": ["claude-sonnet-4", "gpt-5"],
        }
    }))
    .expect("legacy gateway");
    assert!(legacy.model_details.is_empty());
    let resolved_legacy = legacy.resolved_models();
    assert_eq!(resolved_legacy.len(), 2);
    assert_eq!(resolved_legacy[0].id, "claude-sonnet-4");
    assert_eq!(resolved_legacy[0].label, "claude-sonnet-4");
    assert_eq!(resolved_legacy[1].id, "gpt-5");
    assert_eq!(resolved_legacy[1].label, "gpt-5");

    let enriched = gateway(&json!({
        "gateway": {
            "base_url": "http://127.0.0.1:3625",
            "models": [
                "anthropic/claude-sonnet-4",
                "zenmux-builder/claude-sonnet-4",
                "plain-model"
            ],
            "model_details": [
                {
                    "id": "anthropic/claude-sonnet-4",
                    "display_name": "claude-sonnet-4 (Anthropic)",
                    "provider": "anthropic",
                    "provider_label": "Anthropic",
                    "max_tokens": 200000,
                    "max_output_tokens": 64000
                },
                {
                    "id": "zenmux-builder/claude-sonnet-4",
                    "provider": "zenmux-builder",
                    "provider_label": "ZenMux Builder"
                },
                {
                    "id": "extra-only-in-details",
                    "provider": "copilot",
                    "provider_label": "GitHub Copilot"
                }
            ]
        }
    }))
    .expect("enriched gateway");
    let resolved = enriched.resolved_models();
    assert_eq!(resolved.len(), 4);
    assert_eq!(resolved[0].id, "anthropic/claude-sonnet-4");
    assert_eq!(resolved[0].label, "claude-sonnet-4 (Anthropic)");
    assert_eq!(resolved[0].provider.as_deref(), Some("anthropic"));
    assert_eq!(resolved[0].max_tokens, Some(200000));
    assert_eq!(resolved[0].max_output_tokens, Some(64000));

    assert_eq!(resolved[1].id, "zenmux-builder/claude-sonnet-4");
    assert_eq!(
        resolved[1].label,
        "zenmux-builder/claude-sonnet-4 (ZenMux Builder)"
    );
    assert_eq!(resolved[1].provider.as_deref(), Some("zenmux-builder"));

    assert_eq!(resolved[2].id, "plain-model");
    assert_eq!(resolved[2].label, "plain-model");

    assert_eq!(resolved[3].id, "extra-only-in-details");
    assert_eq!(resolved[3].label, "extra-only-in-details (GitHub Copilot)");

    // Only `model_details` provided (omitting `models`): populates both cleanly
    let details_only = gateway(&json!({
        "gateway": {
            "base_url": "http://127.0.0.1:3625",
            "model_details": [
                {"id": "claude-sonnet-4", "provider_label": "Anthropic"}
            ]
        }
    }))
    .expect("details-only gateway");
    assert_eq!(details_only.models, vec!["claude-sonnet-4"]);
    assert_eq!(
        details_only.resolved_models()[0].label,
        "claude-sonnet-4 (Anthropic)"
    );
}

#[test]
fn parses_reasoning_effort_and_model_reasoning_efforts() {
    let gw = gateway(&json!({
        "gateway": {
            "base_url": "http://127.0.0.1:3625",
            "reasoning_effort": "High",
            "model_details": [
                {
                    "id": "anthropic/claude-sonnet-4",
                    "provider_label": "Anthropic",
                    "reasoning_efforts": ["Low", "medium", "high", "high", "max"],
                    "supports_images": true
                },
                {
                    "id": "deepseek/deepseek-r1",
                    "provider_label": "DeepSeek",
                    "supports_images": false
                }
            ]
        }
    }))
    .expect("gateway with effort");
    assert_eq!(gw.reasoning_effort.as_deref(), Some("high"));
    let resolved = gw.resolved_models();
    assert_eq!(
        resolved[0].reasoning_efforts,
        vec!["low", "medium", "high", "max"]
    );
    assert_eq!(resolved[0].supports_images, Some(true));
    assert_eq!(resolved[1].supports_images, Some(false));
}

#[test]
fn shared_model_dedup_limit_clamp_and_thinking_clamp_helpers() {
    let gw = gateway(&json!({
        "gateway": {
            "base_url": "http://127.0.0.1:3625",
            "models": ["m1", "m2", "m1"],
        }
    }))
    .expect("gw");
    let unique = gw.unique_resolved_models();
    assert_eq!(unique.len(), 2);
    assert_eq!(unique[0].id, "m1");
    assert_eq!(unique[1].id, "m2");

    assert_eq!(
        clamp_token_limits(Some(262_144), Some(524_288), 16_384),
        (Some(262_144), Some(262_144))
    );
    assert_eq!(
        clamp_token_limits(Some(262_144), Some(131_072), 16_384),
        (Some(262_144), Some(131_072))
    );
    assert_eq!(
        clamp_token_limits(Some(8_192), None, 16_384),
        (Some(8_192), Some(8_192))
    );
    assert_eq!(
        clamp_token_limits(Some(128_000), None, 16_384),
        (Some(128_000), None)
    );

    let efforts = vec![" None ".to_string(), "HIGH".to_string()];
    assert!(has_reasoning_effort(&efforts, "none"));
    assert!(has_reasoning_effort(&efforts, "high"));
    assert!(!has_reasoning_effort(&efforts, "low"));

    assert_eq!(
        clamp_thinking_level("medium", &["off", "high"]),
        Some("high")
    );
    assert_eq!(clamp_thinking_level("max", &["low", "high"]), Some("high"));
    assert_eq!(clamp_thinking_level("high", &[]), Some("high"));
}

#[test]
fn extracts_private_mcp_servers_from_jsonc_and_toml_excluding_zenpie() {
    let claude_jsonc = r#"{
        // comment with trailing comma
        "mcpServers": {
            "zenpie": {"url": "http://127.0.0.1:3625/mcp"},
            "filesystem": {"command": "npx", "args": ["// keep // inside string"]},
            "github": {"url": "https://example.com/mcp",},
        },
    }"#;
    assert_eq!(
        extract_private_mcp_servers("jsonc", claude_jsonc),
        vec!["filesystem", "github"]
    );

    let opencode_jsonc = r#"{
        "mcp": {
            "$schema": "https://opencode.ai/config.json",
            "servers": {
                "ZenPie": {"type": "remote", "url": "http://127.0.0.1:3625/mcp"},
                "linear": {"type": "remote", "url": "https://mcp.linear.app"}
            },
            "legacy-local": {"type": "local", "command": ["foo"]}
        }
    }"#;
    assert_eq!(
        extract_private_mcp_servers("jsonc", opencode_jsonc),
        vec!["legacy-local", "linear"]
    );

    let zed_jsonc =
        r#"/* block */ { "context_servers": { "zenpie": {}, "postgres": {"command": "pg"} } }"#;
    assert_eq!(
        extract_private_mcp_servers("jsonc", zed_jsonc),
        vec!["postgres"]
    );

    let codex_toml = r#"
[mcp_servers.zenpie]
url = "http://127.0.0.1:3625/mcp"

[mcp_servers."my-db"]
command = "sqlite"

[mcp_servers.my-db.env]
TOKEN = "1"

[mcp_servers.context7] # inline comment
command = "npx"
"#;
    assert_eq!(
        extract_private_mcp_servers("toml", codex_toml),
        vec!["context7", "my-db"]
    );
}

#[test]
fn takeover_backup_renames_existing_files_only_on_matching_scope_and_dimension() {
    static BACKUPS: &[TakeoverBackup] = &[
        TakeoverBackup {
            scope: BackupScope::Global,
            path: "~/.x/mcp-adapter.json",
            backup_path: "~/.x/mcp-adapter.json.bak",
            kind: TakeoverBackupKind::Mcp,
            inspect_format: Some("jsonc"),
        },
        TakeoverBackup {
            scope: BackupScope::Global,
            path: "~/.x/legacy-models.json",
            backup_path: "~/.x/legacy-models.json.bak",
            kind: TakeoverBackupKind::Models,
            inspect_format: None,
        },
        TakeoverBackup {
            scope: BackupScope::Workspace,
            path: "$WORKSPACE/.x/mcp-adapter.json",
            backup_path: "$WORKSPACE/.x/mcp-adapter.json.bak",
            kind: TakeoverBackupKind::Mcp,
            inspect_format: Some("jsonc"),
        },
    ];
    let profile = Profile {
        workspace: Some(Scope {
            structured: &[],
            rules: None,
            skills: None,
        }),
        takeover_backups: BACKUPS,
        ..P
    };

    let reader = |path: &str| match path {
        "~/.x/mcp-adapter.json" => Ok(Some("{\"mcpServers\":{\"old\":{}}}\n".to_string())),
        "~/.x/legacy-models.json" => Ok(Some("{\"models\":[]}\n".to_string())),
        "$WORKSPACE/.x/mcp-adapter.json" => Ok(Some("{\"mcpServers\":{\"ws\":{}}}\n".to_string())),
        _ => Ok(None),
    };

    // merge 模式绝不触碰备份文件
    let merge_plan = plan_with_reader(
        &profile,
        &json!({"mode": "merge", "gateway": {"base_url": "http://127.0.0.1:3625"}}),
        false,
        reader,
    )
    .expect("merge");
    assert!(
        merge_plan["operations"]
            .as_array()
            .expect("ops")
            .iter()
            .all(|op| op["kind"] != "manage_owned_file")
    );

    // unsync 模式绝不触碰备份文件
    let unsync_plan =
        plan_with_reader(&profile, &json!({"scope": "global"}), true, reader).expect("unsync");
    assert!(
        unsync_plan["operations"]
            .as_array()
            .expect("ops")
            .iter()
            .all(|op| op["kind"] != "manage_owned_file")
    );

    // full_takeover 且关闭 sync_mcp：跳过 Mcp 备份，仅备份 Models 项
    let models_only = plan_with_reader(
        &profile,
        &json!({
            "mode": "full_takeover",
            "sync_mcp": false,
            "sync_models": true,
            "gateway": {"base_url": "http://127.0.0.1:3625"}
        }),
        false,
        reader,
    )
    .expect("models only");
    let ops = models_only["operations"].as_array().expect("ops");
    let managed: Vec<&Value> = ops
        .iter()
        .filter(|op| op["kind"] == "manage_owned_file")
        .collect();
    assert_eq!(managed.len(), 2);
    assert_eq!(managed[0]["path"], "~/.x/legacy-models.json.bak");
    assert_eq!(managed[0]["content"], "{\"models\":[]}\n");
    assert_eq!(managed[1]["path"], "~/.x/legacy-models.json");
    assert!(managed[1]["content"].is_null());

    // workspace 作用域仅处理 Workspace 项
    let ws_plan = plan_with_reader(
        &profile,
        &json!({
            "scope": "workspace",
            "mode": "full_takeover",
            "gateway": {"base_url": "http://127.0.0.1:3625"}
        }),
        false,
        reader,
    )
    .expect("workspace");
    assert_eq!(
        ws_plan["operations"],
        json!([
            {
                "kind": "manage_owned_file",
                "path": "$WORKSPACE/.x/mcp-adapter.json.bak",
                "content": "{\"mcpServers\":{\"ws\":{}}}\n"
            },
            {
                "kind": "manage_owned_file",
                "path": "$WORKSPACE/.x/mcp-adapter.json",
                "content": null
            }
        ])
    );

    // 源文件不存在时不生成任何备份操作
    let missing_plan = plan_with_reader(
        &profile,
        &json!({
            "mode": "full_takeover",
            "gateway": {"base_url": "http://127.0.0.1:3625"}
        }),
        false,
        |_| Ok(None),
    )
    .expect("missing");
    assert!(
        missing_plan["operations"]
            .as_array()
            .expect("ops")
            .iter()
            .all(|op| op["kind"] != "manage_owned_file")
    );

    // 源文件超过安全上限时直接报错，绝不截断后删除
    let oversized = "x".repeat(MAX_TAKEOVER_BACKUP_BYTES + 1);
    let err = plan_with_reader(
        &profile,
        &json!({
            "mode": "full_takeover",
            "gateway": {"base_url": "http://127.0.0.1:3625"}
        }),
        false,
        |_| Ok(Some(oversized.clone())),
    )
    .expect_err("oversized must fail");
    assert!(err.message.contains("上限"), "unexpected err: {err}");

    // self_check 校验 agent_paths 覆盖全部备份源路径与目标路径
    let missing_bak_manifest = r#"
id = "agent-x"
agent_paths = [
  "~/.x/config.toml",
  "~/.x/AGENTS.md",
  "~/.x/skills/**",
  "~/.x/mcp-adapter.json",
  "~/.x/legacy-models.json",
  "~/.x/legacy-models.json.bak",
  "$WORKSPACE/.x/**",
]
"#;
    let err = self_check(&profile, missing_bak_manifest).expect_err("missing .bak whitelist");
    assert!(
        err.contains("mcp-adapter.json.bak"),
        "unexpected err: {err}"
    );
}

#[test]
fn takeover_backup_auto_restores_on_unsync_merge_or_disabled_dimension_without_overwriting() {
    static BACKUPS: &[TakeoverBackup] = &[TakeoverBackup {
        scope: BackupScope::Global,
        path: "~/.x/mcp-adapter.json",
        backup_path: "~/.x/mcp-adapter.json.zenpie-bak",
        kind: TakeoverBackupKind::Mcp,
        inspect_format: Some("jsonc"),
    }];
    let profile = Profile {
        takeover_backups: BACKUPS,
        ..P
    };
    let backed_up = "{\"mcpServers\":{\"orig\":{}}}\n";

    // 1. unsync 且原文件不存在：自动还原原文件并删除备份
    let unsync_plan = plan_with_reader(&profile, &json!({"scope": "global"}), true, |path| {
        if path == "~/.x/mcp-adapter.json.zenpie-bak" {
            Ok(Some(backed_up.to_string()))
        } else {
            Ok(None)
        }
    })
    .expect("unsync restore");
    let restored: Vec<&Value> = unsync_plan["operations"]
        .as_array()
        .expect("ops")
        .iter()
        .filter(|op| op["kind"] == "manage_owned_file")
        .collect();
    assert_eq!(
        restored,
        vec![
            &json!({
                "kind": "manage_owned_file",
                "path": "~/.x/mcp-adapter.json",
                "content": backed_up
            }),
            &json!({
                "kind": "manage_owned_file",
                "path": "~/.x/mcp-adapter.json.zenpie-bak",
                "content": null
            }),
        ]
    );

    // 2. 切回 merge 或关闭 sync_mcp：同样自动还原
    for input in [
        json!({"mode": "merge", "gateway": {"base_url": "http://127.0.0.1:3625"}}),
        json!({
            "mode": "full_takeover",
            "sync_mcp": false,
            "gateway": {"base_url": "http://127.0.0.1:3625"}
        }),
    ] {
        let p = plan_with_reader(&profile, &input, false, |path| {
            if path == "~/.x/mcp-adapter.json.zenpie-bak" {
                Ok(Some(backed_up.to_string()))
            } else {
                Ok(None)
            }
        })
        .expect("restore plan");
        let managed: Vec<&Value> = p["operations"]
            .as_array()
            .expect("ops")
            .iter()
            .filter(|op| op["kind"] == "manage_owned_file")
            .collect();
        assert_eq!(managed.len(), 2, "input: {input}");
        assert_eq!(managed[0]["path"], "~/.x/mcp-adapter.json");
        assert_eq!(managed[0]["content"], backed_up);
        assert_eq!(managed[1]["path"], "~/.x/mcp-adapter.json.zenpie-bak");
        assert!(managed[1]["content"].is_null());
    }

    // 3. 若用户期间已新建同名原文件：绝不覆盖，保留备份文件
    let conflict = plan_with_reader(
        &profile,
        &json!({"scope": "global"}),
        true,
        |path| match path {
            "~/.x/mcp-adapter.json.zenpie-bak" => Ok(Some(backed_up.to_string())),
            "~/.x/mcp-adapter.json" => Ok(Some("{\"mcpServers\":{\"new\":{}}}\n".to_string())),
            _ => Ok(None),
        },
    )
    .expect("conflict skip");
    assert!(
        conflict["operations"]
            .as_array()
            .expect("ops")
            .iter()
            .all(|op| op["kind"] != "manage_owned_file")
    );

    // 4. 备份文件超限时报错，不截断后删除
    let oversized = "y".repeat(MAX_TAKEOVER_BACKUP_BYTES + 1);
    let err = plan_with_reader(&profile, &json!({"scope": "global"}), true, |path| {
        if path == "~/.x/mcp-adapter.json.zenpie-bak" {
            Ok(Some(oversized.clone()))
        } else {
            Ok(None)
        }
    })
    .expect_err("oversized backup must fail");
    assert!(err.message.contains("上限"), "unexpected err: {err}");
}

#[test]
fn owned_files_render_from_base_and_delete_on_unsync() {
    fn render_companion(gw: &Gateway, base: Option<&str>) -> Result<OwnedFileAction, PluginError> {
        if !gw.sync_models {
            return Ok(OwnedFileAction::DeleteIfExists);
        }
        let base_doc = base.and_then(parse_jsonc).unwrap_or_else(|| json!({}));
        let carried = base_doc["custom"].clone();
        Ok(OwnedFileAction::Write(
            json!({"carried": carried, "models": gw.models}).to_string(),
        ))
    }

    const OWNED_FILES: &[OwnedFile] = &[OwnedFile {
        scope: BackupScope::Global,
        path: "~/.x/zenpie-settings.json",
        format: "json",
        base_path: Some("~/.x/settings.json"),
        render: render_companion,
    }];

    let profile = Profile {
        plugin_id: "agent-owned",
        agent_id: "owned",
        label: "Owned",
        binary: "owned",
        owned_files: OWNED_FILES,
        ..Profile::DEFAULTS
    };

    // 1. 同步时只读 base_path 并写入受管伴随文件
    let p = plan_with_reader(
        &profile,
        &json!({
            "scope": "global",
            "gateway": {"base_url": "http://127.0.0.1:3625", "models": ["m1"]},
        }),
        false,
        |path| {
            if path == "~/.x/settings.json" {
                Ok(Some(
                    "// user settings\n{\"custom\": \"keep\",}\n".to_string(),
                ))
            } else {
                Ok(None)
            }
        },
    )
    .expect("owned sync");
    let ops = p["operations"].as_array().expect("ops");
    assert_eq!(ops.len(), 1);
    assert_eq!(ops[0]["kind"], "manage_owned_file");
    assert_eq!(ops[0]["path"], "~/.x/zenpie-settings.json");
    let parsed: Value = serde_json::from_str(ops[0]["content"].as_str().expect("content")).unwrap();
    assert_eq!(parsed, json!({"carried": "keep", "models": ["m1"]}));

    // 2. sync_models = false 且伴随文件不存在时跳过（无冗余删除）
    let skipped = plan_with_reader(
        &profile,
        &json!({
            "scope": "global",
            "sync_models": false,
            "gateway": {"base_url": "http://127.0.0.1:3625", "models": ["m1"]},
        }),
        false,
        |_| Ok(None),
    )
    .expect("owned skip");
    assert!(skipped["operations"].as_array().expect("ops").is_empty());

    // 2b. sync_models = false 且伴随文件已存在时删除，退回 Agent 原配置
    let cleaned = plan_with_reader(
        &profile,
        &json!({
            "scope": "global",
            "sync_models": false,
            "gateway": {"base_url": "http://127.0.0.1:3625", "models": ["m1"]},
        }),
        false,
        |path| {
            if path == "~/.x/zenpie-settings.json" {
                Ok(Some("{\"modelProvider\":\"gemini\"}\n".to_string()))
            } else {
                Ok(None)
            }
        },
    )
    .expect("owned delete on sync_models=false");
    assert_eq!(
        cleaned["operations"],
        json!([{"kind": "manage_owned_file", "path": "~/.x/zenpie-settings.json", "content": null}])
    );

    // 3. unsync 删除伴随文件，不触碰 base_path
    let unsync = plan_with_reader(&profile, &json!({"scope": "global"}), true, |_| Ok(None))
        .expect("owned unsync");
    assert_eq!(
        unsync["operations"],
        json!([{"kind": "manage_owned_file", "path": "~/.x/zenpie-settings.json", "content": null}])
    );

    // 4. describe 表格包含受管伴随文件
    let ui = describe(&profile);
    let rows = ui["nodes"][0]["children"][2]["rows"].as_array().unwrap();
    assert!(rows.contains(&json!(["~/.x/zenpie-settings.json", "json"])));

    // 5. self_check 同时校验 path 与 base_path 白名单
    let missing_base = r#"id = "agent-owned"
[capabilities]
agent_paths = ["~/.x/zenpie-settings.json"]
"#;
    assert!(self_check(&profile, missing_base).is_err());

    let complete = r#"id = "agent-owned"
[capabilities]
agent_paths = ["~/.x/settings.json", "~/.x/zenpie-settings.json"]
"#;
    self_check(&profile, complete).expect("self_check passes with both paths");
}

#[test]
fn model_cleanup_merges_into_same_file_skips_missing_and_parses_toml_yaml() {
    fn mcp_only(gw: &Gateway) -> Vec<Entry> {
        if !gw.sync_mcp {
            return Vec::new();
        }
        vec![entry(&["mcpServers", "zenpie", "url"], json!(gw.mcp))]
    }

    fn clean_cfg(raw: &str, _gw: &Gateway) -> Vec<&'static [&'static str]> {
        let Some(doc) = parse_jsonc(raw) else {
            return Vec::new();
        };
        let mut keys: Vec<&'static [&'static str]> = Vec::new();
        if jsonc_has_path(&doc, &["providers", "zenpie"]) {
            keys.push(&["providers", "zenpie"]);
        }
        if jsonc_str_at(&doc, &["defaultProvider"]) == Some("zenpie") {
            keys.push(&["defaultProvider"]);
        }
        keys
    }

    const CLEANUPS: &[ModelCleanup] = &[ModelCleanup {
        scope: BackupScope::Global,
        path: "~/.x/settings.json",
        format: "jsonc",
        keys_to_remove: clean_cfg,
    }];

    let profile = Profile {
        plugin_id: "agent-clean",
        agent_id: "clean",
        label: "Clean",
        binary: "clean",
        global: Scope {
            structured: &[Structured {
                path: "~/.x/settings.json",
                format: "jsonc",
                entries: mcp_only,
                owned: &[&["mcpServers", "zenpie"]],
            }],
            rules: None,
            skills: None,
        },
        model_cleanups: CLEANUPS,
        ..Profile::DEFAULTS
    };

    // 1. 文件不存在且 sync_mcp=false -> 不产生空删除操作
    let missing = plan_with_reader(
        &profile,
        &json!({
            "sync_models": false,
            "sync_mcp": false,
            "gateway": {"base_url": "http://127.0.0.1:3625"}
        }),
        false,
        |_| Ok(None),
    )
    .expect("missing");
    assert!(missing["operations"].as_array().unwrap().is_empty());

    // 2. 文件存在且属于用户自有 provider -> 绝不误删 defaultProvider
    let user_own = plan_with_reader(
        &profile,
        &json!({
            "sync_models": false,
            "sync_mcp": false,
            "gateway": {"base_url": "http://127.0.0.1:3625"}
        }),
        false,
        |_| Ok(Some(r#"{"defaultProvider":"anthropic"}"#.to_string())),
    )
    .expect("user own");
    assert!(user_own["operations"].as_array().unwrap().is_empty());

    // 3. 文件存在且包含 ZenPie 模型配置，同时开启 sync_mcp -> 合并进同一个 edit_structured
    let merged = plan_with_reader(
        &profile,
        &json!({
            "sync_models": false,
            "sync_mcp": true,
            "gateway": {"base_url": "http://127.0.0.1:3625"}
        }),
        false,
        |_| {
            Ok(Some(
                r#"{"providers":{"zenpie":{}},"defaultProvider":"zenpie"}"#.to_string(),
            ))
        },
    )
    .expect("merged");
    let ops = merged["operations"].as_array().unwrap();
    assert_eq!(ops.len(), 1);
    assert_eq!(
        ops[0]["edits"],
        json!([
            {"keys": ["mcpServers", "zenpie", "url"], "value": "http://127.0.0.1:3625/mcp"},
            {"keys": ["providers", "zenpie"]},
            {"keys": ["defaultProvider"]},
        ])
    );

    // 4. TOML 与 YAML 解析辅助
    let toml_sample = "model_provider = \"zenpie\"\nmodel = 'gpt-5'\n[model_providers.zenpie]\nbase_url = \"http://127.0.0.1:3625/v1\"\n";
    assert!(toml_has_table(toml_sample, "model_providers.zenpie"));
    assert!(!toml_has_table(toml_sample, "profiles.zenpie"));
    assert_eq!(
        toml_top_string(toml_sample, "model_provider").as_deref(),
        Some("zenpie")
    );
    assert_eq!(
        toml_top_string(toml_sample, "model").as_deref(),
        Some("gpt-5")
    );
    assert_eq!(toml_top_string(toml_sample, "base_url"), None);

    let yaml_sample = "GOOSE_PROVIDER: zenpie # comment\nmodelRoles:\n  default: \"zenpie/claude-sonnet\"\nproviders:\n  zenpie:\n    auth: apiKey\n";
    assert_eq!(
        yaml_top_scalar(yaml_sample, "GOOSE_PROVIDER").as_deref(),
        Some("zenpie")
    );
    assert_eq!(
        yaml_nested_scalar(yaml_sample, "modelRoles", "default").as_deref(),
        Some("zenpie/claude-sonnet")
    );
    assert!(yaml_has_nested_key(yaml_sample, "providers", "zenpie"));
    assert!(!yaml_has_nested_key(yaml_sample, "providers", "anthropic"));
}

#[test]
fn launch_spec_serializes_and_preserves_backward_compat_when_none() {
    // 默认 Profile（launch = None）不输出 launch 键，保持向后兼容
    let without_launch = list_agents(&P);
    assert!(without_launch[0].get("launch").is_none());

    // 完整 LaunchSpec 序列化字段名与值精确匹配宿主契约
    let full = LaunchSpec {
        env: &[
            ("GEMINI_API_KEY", "{key}"),
            ("GOOGLE_GEMINI_BASE_URL", "{url}"),
        ],
        args: &["--settings", "{config}"],
        config_path: Some("~/.gemini/antigravity-cli/zenpie-settings.json"),
        model_field: Some("model"),
        model_flag: Some("--model"),
        plain_args: &["remote-control", "--remote-control", "-remote-control"],
    };
    let with_full = Profile {
        launch: Some(full),
        ..P
    };
    let listed = list_agents(&with_full);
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

    // 可选字段为 None 时省略对应 JSON 键
    let minimal = LaunchSpec {
        env: &[("API_KEY", "{key}")],
        args: &[],
        config_path: None,
        model_field: None,
        model_flag: None,
        plain_args: &[],
    };
    assert_eq!(
        minimal.to_json(),
        json!({
            "env": { "API_KEY": "{key}" },
            "args": [],
            "plain_args": [],
        })
    );

    // self_check 校验 launch.config_path 落在 agent_paths 内
    let manifest_missing = r#"id = "agent-x"
agent_paths = [
  "~/.x/config.toml",
  "~/.x/AGENTS.md",
  "~/.x/skills/**",
]
"#;
    let err = self_check(&with_full, manifest_missing).expect_err("missing launch config_path");
    assert!(
        err.contains("zenpie-settings.json"),
        "unexpected err: {err}"
    );

    let manifest_ok = r#"id = "agent-x"
agent_paths = [
  "~/.x/config.toml",
  "~/.x/AGENTS.md",
  "~/.x/skills/**",
  "~/.gemini/antigravity-cli/zenpie-settings.json",
]
"#;
    self_check(&with_full, manifest_ok).expect("self_check passes with launch config_path");
}
