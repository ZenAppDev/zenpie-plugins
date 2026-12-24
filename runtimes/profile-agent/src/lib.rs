use serde::Deserialize;
use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;
use zenpie_plugins_kit::agent::{
    Gateway, append_legacy_cleanup_ops, clamp_token_limits, extract_private_mcp_servers,
    gateway as parse_gateway, is_zenpie_key, is_zenpie_url, jsonc_has_path, jsonc_str_at,
    parse_jsonc, toml_has_table, toml_top_string, yaml_top_scalar,
};
use zenpie_plugins_kit::agent_skills::{
    ROUTER_SKILL_NAME, build_dynamic_skills_router, parse_dynamic_skills,
};

#[derive(Debug, Clone, Deserialize)]
pub struct AuthDeliveryData {
    pub kind: String,
    pub agent_key_id: String,
    pub notice: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WriteWhen {
    Always,
    SyncModels,
    SyncMcp,
    SyncModelsAndKey,
    SyncMcpAndBearer,
    SyncModelsAndFirstModel,
    SyncModelsAndModelsNonEmpty,
    ReasoningEffortChanged,
    FullTakeoverSyncModels,
    FullTakeoverSyncMcp,
}

#[derive(Debug, Clone, Deserialize)]
pub struct WriteRule {
    pub when: WriteWhen,
    pub keys: Vec<String>,
    #[serde(default)]
    pub takeover_keys: Option<Vec<String>>,
    pub value: Value,
    #[serde(default)]
    pub takeover_value: Option<Value>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct StructuredSpec {
    pub path: String,
    pub format: String,
    pub owned: Vec<Vec<String>>,
    #[serde(default)]
    pub preset: Option<String>,
    #[serde(default)]
    pub mcp_server_url_key: Option<String>,
    #[serde(default)]
    pub mcp_server_include_type: Option<bool>,
    #[serde(default)]
    pub writes: Vec<WriteRule>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ScopeSpec {
    #[serde(default)]
    pub structured: Vec<StructuredSpec>,
    #[serde(default)]
    pub rules: Option<String>,
    #[serde(default)]
    pub skills: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CleanupPredicate {
    JsoncHasPath { keys: Vec<String> },
    JsoncStrEq { keys: Vec<String>, value: String },
    JsoncIsZenpieUrl { keys: Vec<String> },
    JsoncIsZenpieKey { keys: Vec<String> },
    TomlHasTable { table: String },
    TomlTopEq { key: String, value: String },
    YamlIsZenpieUrl { key: String },
    YamlIsZenpieKey { key: String },
}

#[derive(Debug, Clone, Deserialize)]
pub struct CleanupCheck {
    pub predicate: CleanupPredicate,
    pub remove_keys: Vec<Vec<String>>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CleanupRuleSpec {
    pub scope: String,
    pub path: String,
    pub format: String,
    pub checks: Vec<CleanupCheck>,
}

fn default_true() -> bool {
    true
}

fn default_model_support() -> String {
    "sync".to_string()
}

#[derive(Debug, Clone, Deserialize)]
pub struct DeclarativeAgentSpec {
    pub runtime: String,
    pub plugin_id: String,
    pub agent_id: String,
    pub label: String,
    #[serde(default)]
    pub short_label: Option<String>,
    #[serde(default)]
    pub aliases: Vec<String>,
    pub binary: String,
    #[serde(default)]
    pub probe_paths: Vec<String>,
    #[serde(default)]
    pub auth_delivery: Option<AuthDeliveryData>,
    pub global: ScopeSpec,
    #[serde(default)]
    pub workspace: Option<ScopeSpec>,
    #[serde(default)]
    pub model_cleanups: Vec<CleanupRuleSpec>,
    #[serde(default)]
    pub legacy_cleanup_files: Vec<String>,
    #[serde(default)]
    pub legacy_cleanup_rules: Vec<String>,
    #[serde(default = "default_true")]
    pub progressive_skills: bool,
    #[serde(default = "default_model_support")]
    pub model_support: String,
    #[serde(default = "default_true")]
    pub supports_mcp: bool,
    #[serde(default)]
    pub supports_reasoning_effort: bool,
    #[serde(default)]
    pub default_max_tokens: Option<u64>,
}

impl DeclarativeAgentSpec {
    pub fn parse_json(bytes: &[u8]) -> Result<Self, String> {
        let spec: Self = serde_json::from_slice(bytes).map_err(|e| format!("spec.json: {e}"))?;
        if spec.runtime != "profile-agent" {
            return Err(format!(
                "expected runtime profile-agent, got {}",
                spec.runtime
            ));
        }
        if spec.plugin_id.is_empty() || spec.agent_id.is_empty() || spec.label.is_empty() {
            return Err("spec.json missing required identity fields".into());
        }
        if !matches!(spec.model_support.as_str(), "sync" | "manual" | "none") {
            return Err(format!("invalid model_support: {}", spec.model_support));
        }
        Ok(spec)
    }

    pub fn rules_paths(&self) -> Vec<&str> {
        let mut out = Vec::new();
        if let Some(r) = self.global.rules.as_deref() {
            out.push(r);
        }
        if let Some(ws) = &self.workspace
            && let Some(r) = ws.rules.as_deref()
            && !out.contains(&r)
        {
            out.push(r);
        }
        out
    }

    pub fn normalized_aliases(&self) -> Vec<&str> {
        let mut out = Vec::new();
        for raw in &self.aliases {
            let trimmed = raw.trim();
            if trimmed.is_empty()
                || trimmed.eq_ignore_ascii_case(&self.agent_id)
                || out.iter().any(|e: &&str| e.eq_ignore_ascii_case(trimmed))
            {
                continue;
            }
            out.push(trimmed);
        }
        out
    }

    pub fn list_agents(&self) -> Value {
        let short = self
            .short_label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.label);
        let scopes = if self.workspace.is_some() {
            json!(["global", "workspace"])
        } else {
            json!(["global"])
        };
        let mut entry = json!({
            "id": self.agent_id,
            "label": self.label,
            "short_label": short,
            "aliases": self.normalized_aliases(),
            "binary": self.binary,
            "probe_paths": self.probe_paths,
            "scopes": scopes,
            "skills": self.global.skills.is_some(),
            "skills_dir": self.global.skills,
            "progressive_skills": self.progressive_skills,
            "rules_paths": self.rules_paths(),
            "model_support": self.model_support,
            "supports_mcp": self.supports_mcp,
            "supports_reasoning_effort": self.supports_reasoning_effort,
        });
        if let Some(ad) = &self.auth_delivery {
            entry["auth_delivery"] = json!({
                "kind": ad.kind,
                "agent_key_id": ad.agent_key_id,
                "notice": ad.notice,
            });
        }
        Value::Array(vec![entry])
    }

    pub fn describe(&self) -> Value {
        let mut files: Vec<Value> = self
            .global
            .structured
            .iter()
            .map(|s| json!([s.path, s.format]))
            .collect();
        if let Some(r) = self.global.rules.as_deref() {
            files.push(json!([r, "markdown"]));
        }
        json!({
            "layout": "grid_cards",
            "nodes": [{
                "type": "section",
                "title": self.label,
                "children": [
                    { "type": "key_value", "label": "工具标识", "value": self.agent_id },
                    { "type": "key_value", "label": "检测命令", "value": self.binary },
                    { "type": "table", "columns": ["配置文件", "格式"], "rows": files },
                    {
                        "type": "key_value",
                        "label": "适用范围",
                        "value": if self.workspace.is_some() { "全局 / 项目目录" } else { "全局" }
                    }
                ]
            }]
        })
    }

    pub fn detect(
        &self,
        read_exists: impl Fn(&str) -> Result<bool, PluginError>,
        read_text: impl Fn(&str) -> Result<Option<String>, PluginError>,
        binary: Option<Value>,
    ) -> Result<Value, PluginError> {
        let mut configs: Vec<&str> = Vec::new();
        let mut private_mcp_servers: Vec<String> = Vec::new();
        for s in &self.global.structured {
            if read_exists(&s.path)? {
                configs.push(&s.path);
                if let Ok(Some(raw)) = read_text(&s.path) {
                    private_mcp_servers.extend(extract_private_mcp_servers(&s.format, &raw));
                }
            }
        }
        if let Some(path) = self.global.rules.as_deref()
            && read_exists(path)?
        {
            configs.push(path);
        }
        private_mcp_servers.sort();
        private_mcp_servers.dedup();
        Ok(json!({
            "agent": self.agent_id,
            "installed": binary.is_some(),
            "binary": binary.unwrap_or(Value::Null),
            "probe_paths": self.probe_paths,
            "configs": configs,
            "private_mcp_servers": private_mcp_servers,
            "rules_paths": self.rules_paths(),
            "skills_dir": self.global.skills,
        }))
    }

    pub fn plan_with_reader<F>(
        &self,
        input: &Value,
        unsync: bool,
        mut read_file: F,
    ) -> Result<Value, PluginError>
    where
        F: FnMut(&str) -> Result<Option<String>, PluginError>,
    {
        let scope_name = input
            .get("scope")
            .and_then(Value::as_str)
            .unwrap_or("global");
        let scope = match scope_name {
            "global" => &self.global,
            "workspace" => self.workspace.as_ref().ok_or_else(|| {
                PluginError::invalid_input(format!("{} 不支持项目级同步", self.label))
            })?,
            other => return Err(PluginError::invalid_input(format!("未知作用域 {other}"))),
        };
        let mut ops = Vec::new();
        let gw = if unsync {
            None
        } else {
            Some(parse_gateway(input)?)
        };
        let unsync_probe = unsync.then(|| {
            input
                .get("gateway")
                .filter(|v| !v.is_null())
                .and_then(|_| parse_gateway(input).ok())
                .unwrap_or_else(Gateway::unsync_probe)
        });
        for s in &scope.structured {
            let edits: Vec<Value> = match &gw {
                None => {
                    let probe = unsync_probe.as_ref().expect("unsync probe");
                    let cleanup = self
                        .model_cleanups
                        .iter()
                        .find(|c| c.scope == scope_name && c.path == s.path);
                    if let Some(mc) = cleanup
                        && let Some(raw) = read_file(&s.path)?
                    {
                        let mut keys = eval_cleanup(mc, &raw, probe);
                        for mcp_key in mcp_owned_keys(s, probe, self.default_max_tokens) {
                            if mcp_key.iter().all(|seg| raw.contains(seg))
                                && !keys.contains(&mcp_key)
                            {
                                keys.push(mcp_key);
                            }
                        }
                        keys.into_iter().map(|k| json!({ "keys": k })).collect()
                    } else {
                        s.owned.iter().map(|k| json!({ "keys": k })).collect()
                    }
                }
                Some(gw) => render_structured_entries(s, gw, self.default_max_tokens)
                    .into_iter()
                    .map(|(k, v)| json!({ "keys": k, "value": v }))
                    .collect(),
            };
            if !edits.is_empty() {
                ops.push(json!({
                    "kind": "edit_structured",
                    "path": s.path,
                    "format": s.format,
                    "edits": edits,
                }));
            }
        }
        if let Some(gw) = &gw {
            if !gw.sync_models {
                for mc in self.model_cleanups.iter().filter(|c| c.scope == scope_name) {
                    let Some(raw) = read_file(&mc.path)? else {
                        continue;
                    };
                    let keys = eval_cleanup(mc, &raw, gw);
                    if keys.is_empty() {
                        continue;
                    }
                    let mut delete_edits: Vec<Value> =
                        keys.into_iter().map(|k| json!({ "keys": k })).collect();
                    if let Some(arr) = ops
                        .iter_mut()
                        .find(|op| op["kind"] == "edit_structured" && op["path"] == mc.path)
                        .and_then(|op| op.get_mut("edits"))
                        .and_then(Value::as_array_mut)
                    {
                        arr.append(&mut delete_edits);
                    } else {
                        ops.push(json!({
                            "kind": "edit_structured",
                            "path": mc.path,
                            "format": mc.format,
                            "edits": delete_edits,
                        }));
                    }
                }
            }
            if !gw.sync_mcp {
                for s in &scope.structured {
                    let targets = mcp_owned_keys(s, gw, self.default_max_tokens);
                    if targets.is_empty() {
                        continue;
                    }
                    let Some(raw) = read_file(&s.path)? else {
                        continue;
                    };
                    let mut delete_edits: Vec<Value> = targets
                        .into_iter()
                        .filter(|keys| keys.iter().all(|seg| raw.contains(seg)))
                        .map(|keys| json!({ "keys": keys }))
                        .collect();
                    if delete_edits.is_empty() {
                        continue;
                    }
                    if let Some(arr) = ops
                        .iter_mut()
                        .find(|op| op["kind"] == "edit_structured" && op["path"] == s.path)
                        .and_then(|op| op.get_mut("edits"))
                        .and_then(Value::as_array_mut)
                    {
                        arr.append(&mut delete_edits);
                    } else {
                        ops.push(json!({
                            "kind": "edit_structured",
                            "path": s.path,
                            "format": s.format,
                            "edits": delete_edits,
                        }));
                    }
                }
            }
        }
        if !self.legacy_cleanup_files.is_empty() || !self.legacy_cleanup_rules.is_empty() {
            let files: Vec<&str> = self
                .legacy_cleanup_files
                .iter()
                .map(String::as_str)
                .collect();
            let rules: Vec<&str> = self
                .legacy_cleanup_rules
                .iter()
                .map(String::as_str)
                .collect();
            append_legacy_cleanup_ops(&self.plugin_id, &files, &rules, &mut ops, &mut read_file)?;
        }
        if let Some(path) = scope.rules.as_deref() {
            match (unsync, input.get("rules")) {
                (true, _) | (false, Some(Value::Null)) => {
                    ops.push(
                        json!({ "kind": "edit_managed_markdown", "path": path, "body": null }),
                    );
                }
                (false, Some(Value::String(body))) if !body.trim().is_empty() => {
                    if gw.as_ref().is_some_and(|g| g.full_takeover) {
                        let mut normalized = body.replace("\r\n", "\n").replace('\r', "\n");
                        if !normalized.is_empty() && !normalized.ends_with('\n') {
                            normalized.push('\n');
                        }
                        ops.push(json!({
                            "kind": "manage_owned_file",
                            "path": path,
                            "content": normalized,
                        }));
                    } else {
                        ops.push(json!({
                            "kind": "edit_managed_markdown",
                            "path": path,
                            "body": body,
                        }));
                    }
                }
                (false, None) | (false, Some(Value::String(_))) => {
                    ops.push(
                        json!({ "kind": "edit_managed_markdown", "path": path, "body": null }),
                    );
                }
                (false, Some(_)) => {
                    return Err(PluginError::invalid_input("rules 必须是字符串"));
                }
            }
        }
        if let Some(target) = scope.skills.as_deref() {
            let mut removed = skill_names(input, "remove_skills");
            let mut active_names: Vec<String> = Vec::new();
            if unsync {
                removed.extend(skill_names(input, "skills"));
            } else {
                for s in input
                    .get("skills")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let name = s
                        .get("name")
                        .and_then(Value::as_str)
                        .ok_or_else(|| PluginError::invalid_input("skills[].name 缺失"))?;
                    let files = s
                        .get("files")
                        .and_then(Value::as_object)
                        .filter(|f| !f.is_empty() && f.values().all(Value::is_string))
                        .ok_or_else(|| {
                            PluginError::invalid_input(format!(
                                "技能 {name} 的 files 必须是非空的文本表"
                            ))
                        })?;
                    active_names.push(name.to_string());
                    ops.push(json!({
                        "kind": "sync_skill",
                        "name": name,
                        "target": target,
                        "files": files,
                    }));
                }
                let dynamic_skills = parse_dynamic_skills(input)?;
                if self.progressive_skills {
                    if !dynamic_skills.is_empty()
                        && !active_names.iter().any(|n| n == ROUTER_SKILL_NAME)
                    {
                        let router_files = build_dynamic_skills_router(target, &dynamic_skills);
                        active_names.push(ROUTER_SKILL_NAME.to_string());
                        ops.push(json!({
                            "kind": "sync_skill",
                            "name": ROUTER_SKILL_NAME,
                            "target": target,
                            "files": router_files,
                        }));
                    }
                } else {
                    for skill in dynamic_skills {
                        let Some(files) = skill.files else {
                            continue;
                        };
                        if active_names.contains(&skill.name) {
                            continue;
                        }
                        active_names.push(skill.name.clone());
                        ops.push(json!({
                            "kind": "sync_skill",
                            "name": skill.name,
                            "target": target,
                            "files": files,
                        }));
                    }
                }
            }
            removed.retain(|name| !active_names.iter().any(|active| active == name));
            removed.sort();
            removed.dedup();
            for name in removed {
                ops.push(json!({
                    "kind": "sync_skill",
                    "name": name,
                    "target": target,
                    "files": {},
                }));
            }
            if !unsync && gw.as_ref().is_some_and(|g| g.full_takeover) {
                let prefix = format!("{}/", target.trim_end_matches('/'));
                let mut prune: Vec<String> = input
                    .get("prune_files")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|p| {
                        p.starts_with(&prefix)
                            && !p.contains('\\')
                            && !p
                                .split('/')
                                .any(|seg| seg.is_empty() || seg == "." || seg == "..")
                    })
                    .map(str::to_string)
                    .collect();
                prune.sort();
                prune.dedup();
                for path in prune {
                    ops.push(json!({ "kind": "manage_owned_file", "path": path, "content": null }));
                }
            }
        }
        Ok(json!({ "agent": self.plugin_id, "operations": ops }))
    }

    pub fn self_check(&self, manifest: &str) -> Result<(), String> {
        let id = manifest
            .lines()
            .find_map(|l| l.strip_prefix("id = "))
            .map(|s| s.trim().trim_matches('"'));
        if id != Some(self.plugin_id.as_str()) {
            return Err(format!(
                "spec.plugin_id {} 与清单 id {id:?} 不一致",
                self.plugin_id
            ));
        }
        let entries = manifest_agent_paths(manifest);
        let mut scopes = vec!["global"];
        if self.workspace.is_some() {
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
                let plan = self
                    .plan_with_reader(&input, unsync, |_| Ok(None))
                    .map_err(|e| e.message)?;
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
        for c in &self.model_cleanups {
            if !path_allowed(&c.path, &entries) {
                return Err(format!("模型清理路径 {} 不在 agent_paths 内", c.path));
            }
        }
        for path in self
            .legacy_cleanup_files
            .iter()
            .chain(self.legacy_cleanup_rules.iter())
        {
            if !path_allowed(path, &entries) {
                return Err(format!("遗留清理路径 {path} 不在 agent_paths 内"));
            }
        }
        Ok(())
    }
}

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

fn normalize_path(p: &str) -> String {
    match p.strip_prefix("~/") {
        Some(rest) => format!("$HOME/{rest}"),
        None => p.to_string(),
    }
}

fn path_allowed(path: &str, entries: &[String]) -> bool {
    let path = normalize_path(path);
    entries.iter().any(|e| {
        let e = normalize_path(e);
        match e.strip_suffix("/**").or_else(|| e.strip_suffix("/*")) {
            Some(prefix) => path.starts_with(&format!("{prefix}/")),
            None => path == e,
        }
    })
}

fn skill_names(input: &Value, field: &str) -> Vec<String> {
    input
        .get(field)
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|s| s.as_str().or_else(|| s.get("name")?.as_str()))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn render_structured_entries(
    s: &StructuredSpec,
    gw: &Gateway,
    default_max_tokens: Option<u64>,
) -> Vec<(Vec<String>, Value)> {
    if s.preset.as_deref() == Some("http_mcp_server") {
        if !gw.sync_mcp {
            return Vec::new();
        }
        let url_key = s.mcp_server_url_key.as_deref().unwrap_or("url");
        let include_type = s.mcp_server_include_type.unwrap_or(true);
        let mut server = Map::new();
        if include_type {
            server.insert("type".into(), json!("http"));
        }
        server.insert(url_key.into(), json!(gw.mcp));
        if url_key == "url"
            && let Some(desc) = gw
                .mcp_description
                .as_deref()
                .map(str::trim)
                .filter(|d| !d.is_empty())
        {
            server.insert("description".into(), json!(desc));
        }
        if let Some(b) = gw.bearer() {
            server.insert("headers".into(), json!({ "Authorization": b }));
        }
        return if gw.full_takeover {
            vec![(vec!["mcpServers".into()], json!({ "zenpie": server }))]
        } else {
            vec![(
                vec!["mcpServers".into(), "zenpie".into()],
                Value::Object(server),
            )]
        };
    }

    let mut out = Vec::new();
    for rule in &s.writes {
        if !write_when_matches(&rule.when, gw) {
            continue;
        }
        let use_takeover = gw.full_takeover && rule.takeover_keys.is_some();
        let keys = if use_takeover {
            rule.takeover_keys
                .clone()
                .unwrap_or_else(|| rule.keys.clone())
        } else {
            rule.keys.clone()
        };
        let tmpl = if use_takeover {
            rule.takeover_value.as_ref().unwrap_or(&rule.value)
        } else {
            &rule.value
        };
        let val = resolve_template(tmpl, gw, default_max_tokens);
        out.push((keys, val));
    }
    out
}

fn write_when_matches(when: &WriteWhen, gw: &Gateway) -> bool {
    match when {
        WriteWhen::Always => true,
        WriteWhen::SyncModels => gw.sync_models,
        WriteWhen::SyncMcp => gw.sync_mcp,
        WriteWhen::SyncModelsAndKey => gw.sync_models && gw.key.is_some(),
        WriteWhen::SyncMcpAndBearer => gw.sync_mcp && gw.bearer().is_some(),
        WriteWhen::SyncModelsAndFirstModel => {
            gw.sync_models && !gw.unique_resolved_models().is_empty()
        }
        WriteWhen::SyncModelsAndModelsNonEmpty => {
            gw.sync_models && !gw.unique_resolved_models().is_empty()
        }
        WriteWhen::ReasoningEffortChanged => gw.sync_models && gw.reasoning_effort_changed,
        WriteWhen::FullTakeoverSyncModels => gw.sync_models && gw.full_takeover,
        WriteWhen::FullTakeoverSyncMcp => gw.sync_mcp && gw.full_takeover,
    }
}

fn resolve_template(tmpl: &Value, gw: &Gateway, default_max_tokens: Option<u64>) -> Value {
    match tmpl {
        Value::String(s) => match s.as_str() {
            "$v1" => json!(gw.v1),
            "$mcp" => json!(gw.mcp),
            "$key" => gw.key.as_ref().map_or(Value::Null, |k| json!(k)),
            "$bearer" => gw.bearer().map_or(Value::Null, |b| json!(b)),
            "$bearer_headers" => gw
                .bearer()
                .map_or(Value::Null, |b| json!({ "Authorization": b })),
            "$first_model" => gw
                .unique_resolved_models()
                .first()
                .map_or(Value::Null, |m| json!(m.id)),
            "$models" => Value::Array(
                gw.unique_resolved_models()
                    .into_iter()
                    .map(|m| json!(m.id))
                    .collect(),
            ),
            "$models_crush" => {
                let cap = default_max_tokens.unwrap_or(16_384);
                Value::Array(
                    gw.unique_resolved_models()
                        .into_iter()
                        .map(|m| {
                            let (ctx, out) =
                                clamp_token_limits(m.max_tokens, m.max_output_tokens, cap);
                            json!({
                                "id": m.id,
                                "name": m.label,
                                "context_window": ctx.unwrap_or(128_000),
                                "default_max_tokens": out.unwrap_or(cap),
                            })
                        })
                        .collect(),
                )
            }
            "$reasoning_effort" => gw
                .reasoning_effort
                .as_ref()
                .map_or(Value::Null, |e| json!(e)),
            "$mcp_description" => gw
                .mcp_description
                .as_ref()
                .map_or(Value::Null, |d| json!(d)),
            other => {
                if let Some(prefix) = other.strip_prefix("$first_model_prefixed:") {
                    gw.unique_resolved_models()
                        .first()
                        .map_or(Value::Null, |m| {
                            if m.id.starts_with(prefix) {
                                json!(m.id)
                            } else {
                                json!(format!("{prefix}{}", m.id))
                            }
                        })
                } else {
                    Value::String(other.to_string())
                }
            }
        },
        Value::Array(arr) => Value::Array(
            arr.iter()
                .map(|v| resolve_template(v, gw, default_max_tokens))
                .collect(),
        ),
        Value::Object(map) => {
            let mut out = Map::new();
            for (k, v) in map {
                let resolved = resolve_template(v, gw, default_max_tokens);
                let is_optional_placeholder = matches!(
                    v.as_str(),
                    Some("$key" | "$bearer" | "$bearer_headers" | "$mcp_description")
                );
                if is_optional_placeholder && resolved.is_null() {
                    continue;
                }
                out.insert(k.clone(), resolved);
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

fn eval_cleanup(mc: &CleanupRuleSpec, raw: &str, gw: &Gateway) -> Vec<Vec<String>> {
    let json_doc = (mc.format == "jsonc").then(|| parse_jsonc(raw)).flatten();
    let mut out: Vec<Vec<String>> = Vec::new();
    for check in &mc.checks {
        let hit = match &check.predicate {
            CleanupPredicate::JsoncHasPath { keys } => {
                let refs: Vec<&str> = keys.iter().map(String::as_str).collect();
                json_doc.as_ref().is_some_and(|d| jsonc_has_path(d, &refs))
            }
            CleanupPredicate::JsoncStrEq { keys, value } => {
                let refs: Vec<&str> = keys.iter().map(String::as_str).collect();
                json_doc
                    .as_ref()
                    .and_then(|d| jsonc_str_at(d, &refs))
                    .is_some_and(|actual| actual == value)
            }
            CleanupPredicate::JsoncIsZenpieUrl { keys } => {
                let refs: Vec<&str> = keys.iter().map(String::as_str).collect();
                json_doc
                    .as_ref()
                    .and_then(|d| jsonc_str_at(d, &refs))
                    .is_some_and(|u| is_zenpie_url(u, &gw.v1))
            }
            CleanupPredicate::JsoncIsZenpieKey { keys } => {
                let refs: Vec<&str> = keys.iter().map(String::as_str).collect();
                json_doc
                    .as_ref()
                    .and_then(|d| jsonc_str_at(d, &refs))
                    .is_some_and(|k| is_zenpie_key(k, gw.key.as_deref()))
            }
            CleanupPredicate::TomlHasTable { table } => toml_has_table(raw, table),
            CleanupPredicate::TomlTopEq { key, value } => {
                toml_top_string(raw, key).as_deref() == Some(value.as_str())
            }
            CleanupPredicate::YamlIsZenpieUrl { key } => {
                yaml_top_scalar(raw, key).is_some_and(|u| is_zenpie_url(&u, &gw.v1))
            }
            CleanupPredicate::YamlIsZenpieKey { key } => {
                yaml_top_scalar(raw, key).is_some_and(|k| is_zenpie_key(&k, gw.key.as_deref()))
            }
        };
        if hit {
            for rk in &check.remove_keys {
                if !out.contains(rk) {
                    out.push(rk.clone());
                }
            }
        }
    }
    out
}

fn mcp_owned_keys(
    s: &StructuredSpec,
    gw: &Gateway,
    default_max_tokens: Option<u64>,
) -> Vec<Vec<String>> {
    let mut probe = gw.clone();
    probe.full_takeover = false;
    probe.sync_mcp = false;
    let off_keys: Vec<Vec<String>> = render_structured_entries(s, &probe, default_max_tokens)
        .into_iter()
        .filter(|(_, v)| !v.is_null())
        .map(|(k, _)| k)
        .collect();
    probe.sync_mcp = true;
    let on_keys: Vec<Vec<String>> = render_structured_entries(s, &probe, default_max_tokens)
        .into_iter()
        .filter(|(_, v)| !v.is_null())
        .map(|(k, _)| k)
        .collect();
    let mut targets: Vec<Vec<String>> = Vec::new();
    for k in on_keys {
        if off_keys.contains(&k) {
            continue;
        }
        let matched = s
            .owned
            .iter()
            .filter(|o| !o.is_empty() && k.starts_with(o.as_slice()))
            .max_by_key(|o| o.len())
            .cloned()
            .or_else(|| s.owned.is_empty().then_some(k));
        if let Some(target) = matched
            && !targets.contains(&target)
        {
            targets.push(target);
        }
    }
    targets
}

#[cfg(target_arch = "wasm32")]
fn load_spec() -> Result<&'static DeclarativeAgentSpec, PluginError> {
    use std::sync::OnceLock;
    static SPEC: OnceLock<Result<DeclarativeAgentSpec, String>> = OnceLock::new();
    SPEC.get_or_init(|| {
        let bytes = zenpie_plugin::guest::host::asset_read("spec.json")
            .map_err(|e| format!("读取 spec.json 失败：{e}"))?
            .ok_or_else(|| "缺少 assets/spec.json".to_string())?;
        DeclarativeAgentSpec::parse_json(&bytes)
    })
    .as_ref()
    .map_err(|e| PluginError::internal(e.clone()))
}

#[cfg(not(target_arch = "wasm32"))]
fn load_spec() -> Result<&'static DeclarativeAgentSpec, PluginError> {
    Err(PluginError::unsupported(
        "zenpie-runtime-profile-agent requires wasm32 runtime",
    ))
}

fn list_agents(_: Value) -> Option<Value> {
    zenpie_plugin::result(load_spec().map(DeclarativeAgentSpec::list_agents))
}

fn describe(_: Value) -> Option<Value> {
    zenpie_plugin::result(load_spec().map(DeclarativeAgentSpec::describe))
}

fn invoke_action(_: Value) -> Option<Value> {
    zenpie_plugin::result(Err(PluginError::unsupported(
        "该 AI 工具接入插件无需单独操作，请在「AI 工具」页面一键同步配置",
    )))
}

#[cfg(target_arch = "wasm32")]
mod wasm {
    use super::*;
    use zenpie_plugin::guest::host;

    const MAX_INSPECT_BYTES: u32 = 256 * 1024;

    pub fn detect(_: Value) -> Option<Value> {
        zenpie_plugin::result((|| {
            let spec = load_spec()?;
            let binary = host::probe_binary(&spec.binary)?;
            spec.detect(
                host::path_exists,
                |p| host::read_text_file(p, MAX_INSPECT_BYTES),
                binary,
            )
        })())
    }

    pub fn plan_sync(args: Value) -> Option<Value> {
        zenpie_plugin::result((|| {
            let spec = load_spec()?;
            spec.plan_with_reader(&args["input"], false, |p| {
                host::read_text_file(p, MAX_INSPECT_BYTES)
            })
        })())
    }

    pub fn plan_unsync(args: Value) -> Option<Value> {
        zenpie_plugin::result((|| {
            let spec = load_spec()?;
            spec.plan_with_reader(&args["input"], true, |p| {
                host::read_text_file(p, MAX_INSPECT_BYTES)
            })
        })())
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod wasm {
    use super::*;

    pub fn detect(_: Value) -> Option<Value> {
        zenpie_plugin::result(Err(PluginError::unsupported("requires wasm32 runtime")))
    }

    pub fn plan_sync(_: Value) -> Option<Value> {
        zenpie_plugin::result(Err(PluginError::unsupported("requires wasm32 runtime")))
    }

    pub fn plan_unsync(_: Value) -> Option<Value> {
        zenpie_plugin::result(Err(PluginError::unsupported("requires wasm32 runtime")))
    }
}

zenpie_plugin::abi_section!("agent-plugin");
zenpie_plugin::export!("agent", "list-agents", list_agents);
zenpie_plugin::export!("agent", "detect", wasm::detect);
zenpie_plugin::export!("agent", "plan-sync", wasm::plan_sync);
zenpie_plugin::export!("agent", "plan-unsync", wasm::plan_unsync);
zenpie_plugin::export!("ui-decl", "describe", describe);
zenpie_plugin::export!("ui-decl", "render-view", describe);
zenpie_plugin::export!("ui-decl", "invoke-action", invoke_action);
