use serde_json::{Map, Value, json};
use zenpie_plugins_kit::agent::{
    BackupScope, Entry, FileEdit, FileEdits, Gateway, ModelCleanup, Profile, ResolvedModel, Scope,
    Structured, clamp_agent_thinking_level, entry, is_zenpie_url, jsonc_has_path, jsonc_str_at,
    parse_jsonc,
};

const FREEHAND_KEY_ENV: &str = "ZENPIE_FREEHAND_API_KEY";
const FREEHAND_MAX_TOKEN_LIMIT: u64 = 100_000_000;
const FREEHAND_MAX_MODEL_OPTIONS: usize = 200;
const FREEHAND_MAX_MODELS: usize = 1000;

fn freehand_token_limits(model: &ResolvedModel) -> (Option<u64>, Option<u64>) {
    let ctx = model
        .max_tokens
        .filter(|&v| (1..=FREEHAND_MAX_TOKEN_LIMIT).contains(&v));
    let out = model
        .max_output_tokens
        .filter(|&v| (1..=FREEHAND_MAX_TOKEN_LIMIT).contains(&v))
        .map(|o| ctx.map_or(o, |c| o.min(c)));
    (ctx, out)
}

fn freehand_effort(raw: &str, efforts: &[String]) -> Option<&'static str> {
    let clamped = clamp_agent_thinking_level(raw, efforts, false)?;
    match clamped {
        "off" => Some("none"),
        "minimal" => Some("low"),
        "low" | "medium" | "high" | "xhigh" | "max" => Some(clamped),
        _ => None,
    }
}

fn config(gw: &Gateway) -> Vec<Entry> {
    let mut edits = Vec::new();
    if gw.sync_models {
        let auth_mode = if gw.key.is_some() { "api_key" } else { "none" };
        let resolved = gw.unique_resolved_models();

        let mut conn_config = Map::new();
        conn_config.insert("provider".into(), json!("openai-responses"));
        conn_config.insert("api_base".into(), json!(gw.v1));
        conn_config.insert("auth".into(), json!(auth_mode));

        edits.push(entry(&["provider"], json!("openai-responses")));
        edits.push(entry(&["api_base"], json!(gw.v1)));
        edits.push(entry(&["auth"], json!(auth_mode)));
        edits.push(entry(&["gateway"], Value::Null));

        if gw.key.is_some() {
            conn_config.insert("api_key_env".into(), json!(FREEHAND_KEY_ENV));
            edits.push(entry(&["api_key_env"], json!(FREEHAND_KEY_ENV)));
        } else {
            edits.push(entry(&["api_key_env"], Value::Null));
        }

        if let Some(first) = resolved.first() {
            conn_config.insert("model".into(), json!(first.id));
            edits.push(entry(&["model"], json!(first.id)));

            let (ctx, out) = freehand_token_limits(first);
            if let Some(c) = ctx {
                conn_config.insert("context_window".into(), json!(c));
                edits.push(entry(&["context_window"], json!(c)));
            } else {
                edits.push(entry(&["context_window"], Value::Null));
            }
            if let Some(o) = out {
                conn_config.insert("max_output_tokens".into(), json!(o));
                edits.push(entry(&["max_output_tokens"], json!(o)));
            } else {
                edits.push(entry(&["max_output_tokens"], Value::Null));
            }
        } else {
            edits.push(entry(&["context_window"], Value::Null));
            edits.push(entry(&["max_output_tokens"], Value::Null));
        }

        if gw.reasoning_effort_changed {
            let model_efforts: &[String] = resolved
                .first()
                .map(|m| m.reasoning_efforts.as_slice())
                .unwrap_or(&[]);
            match gw
                .reasoning_effort
                .as_deref()
                .and_then(|raw| freehand_effort(raw, model_efforts))
            {
                Some(level) => {
                    conn_config.insert("reasoning_effort".into(), json!(level));
                    edits.push(entry(&["reasoning_effort"], json!(level)));
                }
                None => {
                    edits.push(entry(&["reasoning_effort"], Value::Null));
                }
            }
        }

        let mut model_options = Map::new();
        for model in resolved.iter().take(FREEHAND_MAX_MODEL_OPTIONS) {
            let (ctx, out) = freehand_token_limits(model);
            let mut opt = Map::new();
            if let Some(c) = ctx {
                opt.insert("context_window".into(), json!(c));
            }
            if let Some(o) = out {
                opt.insert("max_output_tokens".into(), json!(o));
            }
            if !opt.is_empty() {
                model_options.insert(model.id.clone(), Value::Object(opt));
            }
        }
        if !model_options.is_empty() {
            let val = Value::Object(model_options);
            conn_config.insert("model_options".into(), val.clone());
            edits.push(entry(&["model_options"], val));
        } else {
            edits.push(entry(&["model_options"], Value::Null));
        }

        let model_ids: Vec<Value> = resolved
            .iter()
            .take(FREEHAND_MAX_MODELS)
            .map(|m| json!(m.id))
            .collect();
        let mut conn_entry = Map::new();
        conn_entry.insert("name".into(), json!("ZenPie"));
        conn_entry.insert("config".into(), Value::Object(conn_config));
        if !model_ids.is_empty() {
            conn_entry.insert("models".into(), Value::Array(model_ids));
        }
        let conn_val = Value::Object(conn_entry);
        if gw.full_takeover {
            edits.push(entry(&["connections"], json!({ "zenpie": conn_val })));
        } else {
            edits.push(entry(&["connections", "zenpie"], conn_val));
        }
        edits.push(entry(&["active_connection"], json!("zenpie")));
    }

    if gw.sync_mcp {
        let mut server = Map::new();
        server.insert("url".into(), json!(gw.mcp));
        if let Some(bearer) = gw.bearer() {
            server.insert("headers".into(), json!({ "Authorization": bearer }));
        }
        let server_val = Value::Object(server);
        if gw.full_takeover {
            edits.push(entry(&["mcp_servers"], json!({ "zenpie": server_val })));
        } else {
            edits.push(entry(&["mcp_servers", "zenpie"], server_val));
        }
    }
    edits
}

fn auth(gw: &Gateway) -> Vec<Entry> {
    if !gw.sync_models {
        return Vec::new();
    }
    match &gw.key {
        Some(key) => vec![entry(&["api_keys", FREEHAND_KEY_ENV], json!(key))],
        None => Vec::new(),
    }
}

const CONFIG_OWNED: &[&[&str]] = &[
    &["connections", "zenpie"],
    &["active_connection"],
    &["provider"],
    &["api_base"],
    &["api_key_env"],
    &["auth"],
    &["model"],
    &["reasoning_effort"],
    &["context_window"],
    &["max_output_tokens"],
    &["model_options"],
    &["mcp_servers", "zenpie"],
];

const AUTH_OWNED: &[&[&str]] = &[&["api_keys", FREEHAND_KEY_ENV]];

fn cleanup_config(raw: &str, gw: &Gateway) -> Vec<&'static [&'static str]> {
    let Some(doc) = parse_jsonc(raw) else {
        return Vec::new();
    };
    let mut keys: Vec<&'static [&'static str]> = Vec::new();
    if jsonc_has_path(&doc, &["connections", "zenpie"]) {
        keys.push(&["connections", "zenpie"]);
    }
    let active_is_zenpie = jsonc_str_at(&doc, &["active_connection"]) == Some("zenpie");
    let key_env_is_zenpie = jsonc_str_at(&doc, &["api_key_env"]) == Some(FREEHAND_KEY_ENV);
    let url_is_zenpie = jsonc_str_at(&doc, &["api_base"]).is_some_and(|u| is_zenpie_url(u, &gw.v1));
    if active_is_zenpie {
        keys.push(&["active_connection"]);
    }
    if active_is_zenpie || key_env_is_zenpie || url_is_zenpie {
        for path in [
            &["provider"][..],
            &["api_base"][..],
            &["api_key_env"][..],
            &["auth"][..],
            &["model"][..],
            &["reasoning_effort"][..],
            &["context_window"][..],
            &["max_output_tokens"][..],
            &["model_options"][..],
        ] {
            if jsonc_has_path(&doc, path) {
                keys.push(path);
            }
        }
    }
    keys
}

fn cleanup_auth(raw: &str, _gw: &Gateway) -> Vec<&'static [&'static str]> {
    let Some(doc) = parse_jsonc(raw) else {
        return Vec::new();
    };
    if jsonc_has_path(&doc, &["api_keys", FREEHAND_KEY_ENV]) {
        vec![&["api_keys", FREEHAND_KEY_ENV]]
    } else {
        Vec::new()
    }
}

const FREEHAND_CLEANUPS: &[ModelCleanup] = &[
    ModelCleanup {
        scope: BackupScope::Global,
        path: "~/.freehand/config.json",
        format: "jsonc",
        keys_to_remove: cleanup_config,
    },
    ModelCleanup {
        scope: BackupScope::Global,
        path: "~/.freehand/auth.json",
        format: "jsonc",
        keys_to_remove: cleanup_auth,
    },
];

fn clear_stale_auth_key(raw: Option<&str>, gw: Option<&Gateway>) -> Vec<FileEdit> {
    let Some(_) = gw.filter(|g| g.sync_models && g.key.is_none()) else {
        return Vec::new();
    };
    let Some(doc) = raw.and_then(parse_jsonc) else {
        return Vec::new();
    };
    if jsonc_has_path(&doc, &["api_keys", FREEHAND_KEY_ENV]) {
        vec![FileEdit::remove(&["api_keys", FREEHAND_KEY_ENV])]
    } else {
        Vec::new()
    }
}

const FREEHAND_FILE_EDITS: &[FileEdits] = &[FileEdits {
    scope: BackupScope::Global,
    path: "~/.freehand/auth.json",
    format: "jsonc",
    edits: clear_stale_auth_key,
}];

pub static PROFILE: Profile = Profile {
    plugin_id: "agent-freehand",
    agent_id: "freehand",
    label: "Freehand",
    short_label: Some("Freehand"),
    aliases: &["freehand-ai", "microsoft-freehand"],
    binary: "freehand",
    probe_paths: &[
        "~/.local/bin/freehand",
        "~/.local/bin/freehand.exe",
        "%LOCALAPPDATA%/Programs/Freehand/Freehand.exe",
        "%LOCALAPPDATA%/Programs/freehand-desktop/Freehand.exe",
        "%ProgramFiles%/Freehand/Freehand.exe",
        "/Applications/Freehand.app/Contents/MacOS/Freehand",
        "~/Applications/Freehand.app/Contents/MacOS/Freehand",
        "/opt/Freehand/freehand-desktop",
    ],
    global: Scope {
        structured: &[
            Structured {
                path: "~/.freehand/config.json",
                format: "jsonc",
                entries: config,
                owned: CONFIG_OWNED,
            },
            Structured {
                path: "~/.freehand/auth.json",
                format: "jsonc",
                entries: auth,
                owned: AUTH_OWNED,
            },
        ],
        rules: Some("~/.freehand/AGENTS.md"),
        skills: Some("~/.freehand/skills"),
    },
    workspace: Some(Scope {
        structured: &[],
        rules: Some("$WORKSPACE/AGENTS.md"),
        skills: Some("$WORKSPACE/.freehand/skills"),
    }),
    model_cleanups: FREEHAND_CLEANUPS,
    file_edits: FREEHAND_FILE_EDITS,
    progressive_skills: true,
    supports_reasoning_effort: true,
    ..Profile::DEFAULTS
};

zenpie_plugins_kit::agent_plugin_with_file_edits!(PROFILE);
