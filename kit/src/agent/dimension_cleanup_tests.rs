use serde_json::{Value, json};

use super::{
    Entry, Gateway, MAX_TAKEOVER_BACKUP_BYTES, Profile, Scope, Structured, entry, plan_clean,
    plan_clean_with_reader, self_check,
};

fn mixed_entries(gw: &Gateway) -> Vec<Entry> {
    let mut out = Vec::new();
    if gw.sync_models {
        out.push(entry(&["model", "name"], json!("zenpie/model")));
        out.push(entry(
            &["providers", "zenpie"],
            json!({ "base_url": gw.v1 }),
        ));
    }
    if gw.sync_mcp {
        if gw.full_takeover {
            out.push(entry(
                &["mcpServers"],
                json!({ "zenpie": { "url": gw.mcp } }),
            ));
        } else {
            out.push(entry(&["mcpServers", "zenpie", "url"], json!(gw.mcp)));
            out.push(entry(&["mcpServers", "zenpie", "type"], json!("http")));
        }
        out.push(entry(&["legacyMcp"], Value::Null));
    }
    out
}

fn model_cleanup_keys(raw: &str, _: &Gateway) -> Vec<&'static [&'static str]> {
    if raw.contains("zenpie/model") {
        vec![&["model", "name"]]
    } else {
        Vec::new()
    }
}

fn mixed_profile() -> Profile {
    Profile {
        plugin_id: "agent-mix",
        agent_id: "mix",
        label: "Mix",
        global: Scope {
            structured: &[Structured {
                path: "~/.mix/settings.json",
                format: "jsonc",
                entries: mixed_entries,
                owned: &[
                    &["model", "name"],
                    &["providers", "zenpie"],
                    &["mcpServers", "zenpie"],
                    &["legacyMcp"],
                ],
            }],
            rules: Some("~/.mix/GEMINI.md"),
            skills: Some("~/.mix/skills"),
        },
        model_cleanups: &[super::ModelCleanup {
            scope: super::BackupScope::Global,
            path: "~/.mix/settings.json",
            format: "jsonc",
            keys_to_remove: model_cleanup_keys,
        }],
        legacy_cleanup_files: &["~/.mix/old-settings.json"],
        legacy_cleanup_rules: &["~/.mix/OLD.md"],
        ..Profile::DEFAULTS
    }
}

fn managed_block(owner: &str, body: &str) -> String {
    format!(
        "<!-- zenpie:begin owner=\"{owner}\" sha256=\"{}\" -->\n{body}<!-- zenpie:end -->\n",
        crate::sha256_hex(body.as_bytes())
    )
}

#[test]
fn disabling_mcp_collapses_child_keys_and_never_removes_models_even_in_takeover() {
    let profile = mixed_profile();
    let raw = r#"{"model":{"name":"user-model"},"providers":{"zenpie":{"base_url":"http://127.0.0.1:3625/v1"}},"mcpServers":{"zenpie":{"url":"http://127.0.0.1:3625/mcp","type":"http"},"mine":{"url":"keep"}}}"#;
    for mode in ["merge", "full_takeover"] {
        let p = plan_clean_with_reader(
            &profile,
            &json!({
                "scope": "global",
                "mode": mode,
                "sync_models": false,
                "sync_mcp": false,
                "rules": "keep",
                "gateway": { "base_url": "http://127.0.0.1:3625", "api_key": "k" }
            }),
            false,
            |path| {
                if path == "~/.mix/settings.json" {
                    Ok(Some(raw.into()))
                } else {
                    Ok(None)
                }
            },
        )
        .expect("plan");
        let ops = p["operations"].as_array().unwrap();
        let structured: Vec<&Value> = ops
            .iter()
            .filter(|op| op["kind"] == "edit_structured")
            .collect();
        assert_eq!(structured.len(), 1, "同文件只应有一个 edit_structured：{p}");
        assert_eq!(
            structured[0]["edits"],
            json!([{ "keys": ["mcpServers", "zenpie"] }]),
            "应整删 MCP 子树且绝不碰 model / providers / 整个 mcpServers：{structured:?}"
        );
    }
}

#[test]
fn disabling_mcp_skips_missing_files_or_missing_keys() {
    let profile = mixed_profile();
    let no_mcp = r#"{"model":{"name":"user-model"}}"#;
    for content in [None, Some(no_mcp.to_string())] {
        let p = plan_clean_with_reader(
            &profile,
            &json!({
                "scope": "global",
                "sync_models": false,
                "sync_mcp": false,
                "gateway": { "base_url": "http://127.0.0.1:3625" }
            }),
            false,
            |path| {
                if path == "~/.mix/settings.json" {
                    Ok(content.clone())
                } else {
                    Ok(None)
                }
            },
        )
        .expect("plan");
        let ops = p["operations"].as_array().unwrap();
        assert!(
            ops.iter().all(|op| op["kind"] == "edit_managed_markdown"),
            "{p}"
        );
    }
}

#[test]
fn oversized_files_error_instead_of_silently_skipping_cleanup() {
    let profile = mixed_profile();
    let huge = "x".repeat(MAX_TAKEOVER_BACKUP_BYTES + 1);
    let input = json!({
        "scope": "global",
        "sync_models": false,
        "sync_mcp": false,
        "gateway": { "base_url": "http://127.0.0.1:3625" }
    });
    assert!(plan_clean_with_reader(&profile, &input, false, |_| Ok(Some(huge.clone()))).is_err());
    assert!(
        plan_clean_with_reader(&profile, &input, false, |p| {
            if p == "~/.mix/old-settings.json" {
                Ok(Some(huge.clone()))
            } else {
                Ok(None)
            }
        })
        .is_err()
    );
}

#[test]
fn model_and_mcp_cleanup_merge_into_one_structured_edit() {
    let profile = mixed_profile();
    let raw = r#"{"model":{"name":"zenpie/model"},"mcpServers":{"zenpie":{"url":"u"}}}"#;
    let p = plan_clean_with_reader(
        &profile,
        &json!({
            "scope": "global",
            "sync_models": false,
            "sync_mcp": false,
            "rules": "keep",
            "gateway": { "base_url": "http://127.0.0.1:3625" }
        }),
        false,
        |path| {
            if path == "~/.mix/settings.json" {
                Ok(Some(raw.into()))
            } else {
                Ok(None)
            }
        },
    )
    .expect("plan");
    let ops = p["operations"].as_array().unwrap();
    let structured: Vec<&Value> = ops
        .iter()
        .filter(|op| op["kind"] == "edit_structured")
        .collect();
    assert_eq!(structured.len(), 1, "{p}");
    assert_eq!(
        structured[0]["edits"],
        json!([
            { "keys": ["model", "name"] },
            { "keys": ["mcpServers", "zenpie"] }
        ])
    );
}

#[test]
fn clean_disabled_flag_off_keeps_previous_skip_behavior() {
    use super::plan_with_reader;
    let profile = Profile {
        legacy_cleanup_files: &[],
        legacy_cleanup_rules: &[],
        ..mixed_profile()
    };
    let raw = r#"{"mcpServers":{"zenpie":{"url":"u"}}}"#;
    let p = plan_with_reader(
        &profile,
        &json!({
            "scope": "global",
            "sync_models": false,
            "sync_mcp": false,
            "gateway": { "base_url": "http://127.0.0.1:3625" }
        }),
        false,
        |_| Ok(Some(raw.into())),
    )
    .expect("plan");
    assert!(p["operations"].as_array().unwrap().is_empty());
}

#[test]
fn rules_absent_null_or_blank_remove_block_while_nonempty_writes_expected_op() {
    let profile = mixed_profile();
    let base = json!({
        "scope": "global",
        "sync_models": false,
        "sync_mcp": false,
        "gateway": { "base_url": "http://127.0.0.1:3625" }
    });
    for rules in [None, Some(Value::Null), Some(json!("   \n  "))] {
        let mut input = base.clone();
        if let Some(r) = rules {
            input["rules"] = r;
        }
        let p = plan_clean(&profile, &input, false).expect("plan");
        assert_eq!(
            p["operations"],
            json!([{ "kind": "edit_managed_markdown", "path": "~/.mix/GEMINI.md", "body": null }])
        );
    }
    for mode in ["merge", "full_takeover"] {
        let mut input = base.clone();
        input["mode"] = json!(mode);
        input["rules"] = json!("use zenpie");
        let p = plan_clean(&profile, &input, false).expect("plan");
        let expected = if mode == "merge" {
            json!([{ "kind": "edit_managed_markdown", "path": "~/.mix/GEMINI.md", "body": "use zenpie" }])
        } else {
            json!([{ "kind": "manage_owned_file", "path": "~/.mix/GEMINI.md", "content": "use zenpie\n" }])
        };
        assert_eq!(p["operations"], expected);
    }
}

fn has_path(ops: &[Value], kind: &str, path: &str) -> bool {
    ops.iter()
        .any(|op| op["kind"] == kind && op["path"] == path)
}

#[test]
fn legacy_cleanup_strips_only_own_block_preserving_surrounding_text() {
    let profile = mixed_profile();
    let own_block = "<!-- zenpie:begin owner=\"agent-mix\" sha256=\"drifted\" -->\ntampered body\n<!-- zenpie:end -->\n";
    let input = json!({
        "scope": "global",
        "rules": "keep",
        "gateway": { "base_url": "http://127.0.0.1:3625" }
    });
    let sync = plan_clean_with_reader(&profile, &input, false, |path| match path {
        "~/.mix/old-settings.json" => Ok(Some("{}".into())),
        "~/.mix/OLD.md" => Ok(Some(format!("head\n{own_block}tail\n"))),
        _ => Ok(None),
    })
    .expect("sync");
    let sops = sync["operations"].as_array().unwrap();
    assert!(sops.iter().any(|op| op["kind"] == "manage_owned_file"
        && op["path"] == "~/.mix/old-settings.json"
        && op["content"].is_null()));
    assert!(sops.iter().any(|op| op["kind"] == "manage_owned_file"
        && op["path"] == "~/.mix/OLD.md"
        && op["content"] == "head\ntail\n"));

    let foreign = managed_block("other-agent", "foreign\n");
    let only_foreign = plan_clean_with_reader(&profile, &input, false, |path| {
        if path == "~/.mix/OLD.md" {
            Ok(Some(foreign.clone()))
        } else {
            Ok(None)
        }
    })
    .expect("foreign ignored");
    assert!(!has_path(
        only_foreign["operations"].as_array().unwrap(),
        "manage_owned_file",
        "~/.mix/OLD.md"
    ));

    let manifest = "id = \"agent-mix\"\nagent_paths = [\n  \"~/.mix/settings.json\",\n  \"~/.mix/GEMINI.md\",\n  \"~/.mix/skills/**\",\n]\n";
    assert!(self_check(&profile, manifest).is_err());
    let full_manifest = "id = \"agent-mix\"\nagent_paths = [\n  \"~/.mix/settings.json\",\n  \"~/.mix/GEMINI.md\",\n  \"~/.mix/skills/**\",\n  \"~/.mix/old-settings.json\",\n  \"~/.mix/OLD.md\",\n]\n";
    self_check(&profile, full_manifest).expect("full whitelist");
}
