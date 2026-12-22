use serde_json::json;

use super::{Profile, plan, plan_file_edits};

fn manifest_agent_paths(manifest: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut inside = false;
    for line in manifest.lines() {
        let t = line.trim();
        if t.starts_with("agent_paths") {
            inside = true;
        }
        if inside {
            out.extend(t.split('"').skip(1).step_by(2).map(str::to_string));
            if t.ends_with(']') {
                break;
            }
        }
    }
    out
}

fn normalize(p: &str) -> String {
    match p.strip_prefix("~/") {
        Some(rest) => format!("$HOME/{rest}"),
        None => p.to_string(),
    }
}

pub(super) fn path_allowed(path: &str, entries: &[String]) -> bool {
    let path = normalize(path);
    entries.iter().any(|e| {
        let e = normalize(e);
        match e.strip_suffix("/**").or_else(|| e.strip_suffix("/*")) {
            Some(prefix) => path.starts_with(&format!("{prefix}/")),
            None => path == e,
        }
    })
}

pub fn self_check(p: &Profile, manifest: &str) -> Result<(), String> {
    let id = manifest
        .lines()
        .find_map(|l| l.strip_prefix("id = "))
        .map(|s| s.trim().trim_matches('"'));
    if id != Some(p.plugin_id) {
        return Err(format!(
            "Profile.plugin_id {} 与清单 id {id:?} 不一致",
            p.plugin_id
        ));
    }
    let entries = manifest_agent_paths(manifest);
    let mut scopes = vec!["global"];
    if p.workspace.is_some() {
        scopes.push("workspace");
    }
    for scope in scopes {
        for (unsync, mode) in [(false, "merge"), (false, "full_takeover"), (true, "merge")] {
            let input = json!({
                "scope": scope,
                "mode": mode,
                "gateway": {
                    "base_url": "http://127.0.0.1:3625",
                    "api_key": "k",
                    "models": ["m"],
                    "mcp_description": "ZenPie MCP: generate_image, web_search",
                },
                "rules": "r",
                "skills": [{"name": "s", "files": {"SKILL.md": "x"}}],
                "dynamic_skills": [{"name": "dyn", "description": "on-demand", "files": {"SKILL.md": "y"}}],
            });
            let plan = if p.file_edits.is_empty() {
                plan(p, &input, unsync)
            } else {
                plan_file_edits(p, &input, unsync)
            };
            let plan = plan.map_err(|e| e.message)?;
            for op in plan["operations"].as_array().into_iter().flatten() {
                let path = match op["kind"].as_str() {
                    Some("sync_skill") => format!(
                        "{}/{}/.zenpie-managed.json",
                        op["target"].as_str().unwrap_or_default(),
                        op["name"].as_str().unwrap_or_default()
                    ),
                    Some("keychain") => continue,
                    _ => op["path"].as_str().unwrap_or_default().to_string(),
                };
                if !path_allowed(&path, &entries) {
                    return Err(format!("{scope} 计划写入 {path}，不在 agent_paths 内"));
                }
            }
        }
    }
    for b in p.takeover_backups {
        for path in [b.path, b.backup_path] {
            if !path_allowed(path, &entries) {
                return Err(format!("覆盖本地备份路径 {path} 不在 agent_paths 内"));
            }
        }
    }
    for o in p.owned_files {
        for path in [Some(o.path), o.base_path].into_iter().flatten() {
            if !path_allowed(path, &entries) {
                return Err(format!("独立受管文件路径 {path} 不在 agent_paths 内"));
            }
        }
    }
    for c in p.model_cleanups {
        if !path_allowed(c.path, &entries) {
            return Err(format!("模型清理路径 {} 不在 agent_paths 内", c.path));
        }
    }
    for f in p.file_edits {
        if !path_allowed(f.path, &entries) {
            return Err(format!("文件感知编辑路径 {} 不在 agent_paths 内", f.path));
        }
    }
    for path in p.legacy_cleanup_files.iter().chain(p.legacy_cleanup_rules) {
        if !path_allowed(path, &entries) {
            return Err(format!("遗留清理路径 {path} 不在 agent_paths 内"));
        }
    }
    if let Some(path) = p.launch.and_then(|l| l.config_path)
        && !path_allowed(path, &entries)
    {
        return Err(format!("启动配置路径 {path} 不在 agent_paths 内"));
    }
    Ok(())
}
