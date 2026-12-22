use super::*;

fn model_entries(gw: &Gateway) -> Vec<Entry> {
    if !gw.sync_models {
        return Vec::new();
    }
    vec![entry(
        &["model"],
        json!(gw.models.first().cloned().unwrap_or_default()),
    )]
}

fn picker_edits(raw: Option<&str>, gw: Option<&Gateway>) -> Vec<FileEdit> {
    let Some(raw) = raw else {
        return Vec::new();
    };
    if raw.contains("\"mine\": true") {
        return Vec::new();
    }
    match gw {
        Some(gw) if gw.sync_models => {
            vec![FileEdit::set(
                &["modelPicker"],
                json!({"model": gw.models[0]}),
            )]
        }
        _ => vec![FileEdit::remove(&["modelPicker"])],
    }
}

fn workspace_edits(raw: Option<&str>, _: Option<&Gateway>) -> Vec<FileEdit> {
    if raw.is_none() {
        return Vec::new();
    }
    vec![FileEdit::set(&["seen"], json!(true))]
}

static P: Profile = Profile {
    plugin_id: "agent-x",
    agent_id: "x",
    label: "X Tool",
    binary: "x",
    global: Scope {
        structured: &[
            Structured {
                path: "~/.x/settings.json",
                format: "jsonc",
                entries: model_entries,
                owned: &[&["model"]],
            },
            Structured {
                path: "~/.x/other.json",
                format: "jsonc",
                entries: |_: &Gateway| -> Vec<Entry> { Vec::new() },
                owned: &[],
            },
        ],
        rules: None,
        skills: None,
    },
    workspace: Some(Scope {
        structured: &[Structured {
            path: "$WORKSPACE/.x/settings.json",
            format: "jsonc",
            entries: |_: &Gateway| -> Vec<Entry> { Vec::new() },
            owned: &[],
        }],
        rules: None,
        skills: None,
    }),
    file_edits: &[
        FileEdits {
            scope: BackupScope::Global,
            path: "~/.x/settings.json",
            format: "jsonc",
            edits: picker_edits,
        },
        FileEdits {
            scope: BackupScope::Global,
            path: "~/.x/third.json",
            format: "jsonc",
            edits: |_: Option<&str>, _: Option<&Gateway>| -> Vec<FileEdit> { Vec::new() },
        },
        FileEdits {
            scope: BackupScope::Workspace,
            path: "$WORKSPACE/.x/settings.json",
            format: "jsonc",
            edits: workspace_edits,
        },
    ],
    ..Profile::DEFAULTS
};

fn input(scope: &str) -> Value {
    json!({
        "scope": scope,
        "gateway": {"base_url": "http://127.0.0.1:3625", "api_key": "k", "models": ["m-1"]}
    })
}

/// `global` 与 `ws` 分别是两个 settings.json 的现有内容；`None` 表示文件不存在。
fn plan_in(scope: &str, global: Option<&str>, ws: Option<&str>) -> Value {
    plan_file_edits_with_reader(&P, &input(scope), false, |p| {
        let raw = match p {
            "~/.x/settings.json" => global,
            "$WORKSPACE/.x/settings.json" => ws,
            _ => None,
        };
        Ok(raw.map(str::to_string))
    })
    .expect("plan")
}

#[test]
fn sync_appends_hook_edits_after_base_entries_of_the_same_file() {
    let ops = plan_in("global", Some(r#"{"theme":"auto"}"#), None)["operations"]
        .as_array()
        .expect("ops")
        .clone();
    assert_eq!(ops[0]["path"], "~/.x/settings.json");
    assert_eq!(
        ops[0]["edits"],
        json!([
            {"keys": ["model"], "value": "m-1"},
            {"keys": ["modelPicker"], "value": {"model": "m-1"}}
        ])
    );
    // 返回空结果的钩子不产生操作，没有编辑的结构化文件也不进计划
    assert_eq!(ops.len(), 1);
}

#[test]
fn sync_skips_hook_when_file_missing_and_honors_what_the_hook_reads() {
    // 文件不存在：没有钩子编辑，也不会凭空生成操作
    let ops = plan_in("global", None, None)["operations"]
        .as_array()
        .expect("ops")
        .clone();
    assert_eq!(ops.len(), 1);
    assert_eq!(
        ops[0]["edits"],
        json!([{"keys": ["model"], "value": "m-1"}])
    );
    // 钩子读到用户自己的列表后决定不动
    let ops = plan_in("global", Some(r#"{"modelPicker": {"mine": true}}"#), None)["operations"]
        .as_array()
        .expect("ops")
        .clone();
    assert_eq!(
        ops[0]["edits"],
        json!([{"keys": ["model"], "value": "m-1"}])
    );
}

#[test]
fn plan_without_file_edits_never_runs_the_hooks() {
    // agent_plugin! 导出的插件走这条路径：文件在也不跑钩子
    let reader =
        |p: &str| Ok((p == "~/.x/settings.json").then(|| r#"{"theme":"auto"}"#.to_string()));
    for plan in [
        plan_with_reader(&P, &input("global"), false, reader).expect("plan"),
        plan(&P, &input("global"), false).expect("plan"),
    ] {
        assert_eq!(
            plan["operations"][0]["edits"],
            json!([{"keys": ["model"], "value": "m-1"}])
        );
    }
}

#[test]
fn hook_runs_only_in_its_own_scope() {
    // 项目级计划：只跑项目级钩子，全局钩子即使文件在也不跑
    let ops = plan_in("workspace", Some("{}"), Some(r#"{"theme":"auto"}"#))["operations"]
        .as_array()
        .expect("ops")
        .clone();
    assert_eq!(ops.len(), 1);
    assert_eq!(ops[0]["path"], "$WORKSPACE/.x/settings.json");
    assert_eq!(ops[0]["format"], "jsonc");
    assert_eq!(ops[0]["edits"], json!([{"keys": ["seen"], "value": true}]));
    // 项目级文件不存在：项目级钩子同样不跑
    let ops = plan_in("workspace", Some("{}"), None)["operations"]
        .as_array()
        .expect("ops")
        .clone();
    assert!(ops.is_empty());
}

#[test]
fn unsync_passes_no_gateway_and_appends_conditional_removal() {
    let unsync = |raw: &str| {
        plan_file_edits_with_reader(&P, &json!({"scope": "global"}), true, |p| {
            Ok((p == "~/.x/settings.json").then(|| raw.to_string()))
        })
        .expect("unsync")
    };
    assert_eq!(
        unsync("{}")["operations"][0]["edits"],
        json!([{"keys": ["model"]}, {"keys": ["modelPicker"], "value": null}])
    );
    // 用户自己的列表在解绑时保留
    assert_eq!(
        unsync(r#"{"modelPicker": {"mine": true}}"#)["operations"][0]["edits"],
        json!([{"keys": ["model"]}])
    );
}

#[test]
fn self_check_requires_hook_paths_inside_agent_paths() {
    let covered = "\"~/.x/settings.json\", \"~/.x/other.json\", \"$WORKSPACE/.x/settings.json\"";
    let manifest = format!("id = \"agent-x\"\n[capabilities]\nagent_paths = [{covered}]\n");
    let err = self_check(&P, &manifest).expect_err("third.json hook path is not whitelisted");
    assert!(err.contains("文件感知编辑路径 ~/.x/third.json"), "{err}");
    let manifest = format!(
        "id = \"agent-x\"\n[capabilities]\nagent_paths = [{covered}, \"~/.x/third.json\"]\n"
    );
    self_check(&P, &manifest).expect("every hook path whitelisted");
}
