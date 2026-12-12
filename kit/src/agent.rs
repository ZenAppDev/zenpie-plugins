//! `agent` 插件共用的 Plan-Only 计划生成。
//!
//! 每个 Agent 插件只声明一份 [`Profile`]：配置文件在哪、什么格式、要写哪些键、规则文件与技能目录在哪。
//! [`plan`] 是纯函数，把桌面端给的输入翻译成标准 `SyncPlan` JSON，原生目标可直接单测；
//! 真正的落盘由宿主 `zenpie-agent` 复核白名单后执行，插件自己不写任何文件。
//!
//! `plan-sync` / `plan-unsync` 的输入（`input`）：
//!
//! ```json
//! {
//!   "scope": "global",
//!   "mode": "merge",
//!   "sync_models": true,
//!   "sync_mcp": true,
//!   "gateway": {
//!     "base_url": "http://127.0.0.1:3625",
//!     "api_key": "zpk_...",
//!     "mcp_description": "ZenPie MCP: generate_image, generate_video, web_search, fetch",
//!     "models": ["claude-sonnet-4"],
//!     "model_details": [{"id": "claude-sonnet-4", "provider": "anthropic", "provider_label": "Anthropic"}]
//!   },
//!   "rules": "Use ZenPie MCP.",
//!   "skills": [{"name": "pdf", "files": {"SKILL.md": "..."}}],
//!   "dynamic_skills": [{"name": "sql-tune", "description": "...", "files": {"SKILL.md": "..."}}],
//!   "remove_skills": ["old-skill"],
//!   "prune_files": ["~/.x/skills/private/SKILL.md"]
//! }
//! ```
//!
//! - `mode`：`"merge"`（缺省，保留 Agent 原有私有配置，合并写入 ZenPie 受管项）或
//!   `"full_takeover"`（由 ZenPie 接管已勾选维度的全部配置，落盘前仍展示完整 Diff 并自动创建回滚快照）；
//! - `sync_models` / `sync_mcp`：缺省均为 `true`，关闭时对应结构化配置键完全跳过；
//! - `rules` 缺省时不碰规则文件，显式 `null` 时移除本插件的受管区块；`full_takeover` 下覆盖整份规则文件；
//! - `skills` 包含静态模式（`static`）技能；可选 `dynamic_skills` 包含按需模式（`dynamic`）技能，
//!   非空时自动合成为单个 `zenpie-skills` 路由技能（`SKILL.md` 索引 + `.skills/<name>/*` 隐藏正文）；
//! - `prune_files`：仅在 `full_takeover` 模式下清理目标技能目录内非 ZenPie 受管的私有文件（严格校验前缀）；
//! - `plan-unsync` 只需要 `scope`、`skills`（要移除的技能名），删除本插件拥有的键、区块与技能副本。

use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;

use crate::agent_skills::{
    ROUTER_SKILL_NAME, build_dynamic_skills_router, collapse_whitespace, parse_dynamic_skills,
};

/// 模型元数据（可选，经 `gateway.model_details` 传入，供 Agent 展示供应商来源与上下文上限）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelDetail {
    /// 路由主键 / 模型 ID（传给网关推理接口的值）。
    pub id: String,
    /// 显式展示名（优先采用，如 `"claude-sonnet-4 (Anthropic)"`）。
    pub display_name: Option<String>,
    /// 供应商 ID（如 `"anthropic"`、`"zenmux-builder"`）。
    pub provider: Option<String>,
    /// 供应商展示名（如 `"Anthropic"`、`"ZenMux Builder"`）。
    pub provider_label: Option<String>,
    /// 上下文窗口上限（token）。
    pub max_tokens: Option<u64>,
    /// 单次最大输出上限（token）。
    pub max_output_tokens: Option<u64>,
    /// 该模型真实支持的思考强度档位（来自供应商插件 `reasoning_efforts`）。
    pub reasoning_efforts: Vec<String>,
    /// 该模型是否支持图像输入（可选，缺省 `None`）。
    pub supports_images: Option<bool>,
}

impl ModelDetail {
    /// 解析该模型的最佳展示标签：优先 `display_name`，其次 `"{id} ({provider_label})"`，否则回退 `id`。
    pub fn display_label(&self) -> String {
        if let Some(name) = self
            .display_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return name.to_string();
        }
        if let Some(provider_label) = self
            .provider_label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return format!("{} ({provider_label})", self.id);
        }
        self.id.clone()
    }
}

/// 经 [`Gateway::resolved_models`] 归一化的单条模型信息（路由 `id` 与最佳展示 `label` 分离）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedModel {
    /// 路由主键 / 模型 ID（写入 Agent 请求字段）。
    pub id: String,
    /// 最佳展示名（写入 Agent UI 展示字段）。
    pub label: String,
    /// 供应商 ID。
    pub provider: Option<String>,
    /// 供应商展示名。
    pub provider_label: Option<String>,
    /// 上下文窗口上限（token）。
    pub max_tokens: Option<u64>,
    /// 单次最大输出上限（token）。
    pub max_output_tokens: Option<u64>,
    /// 该模型支持的思考强度档位。
    pub reasoning_efforts: Vec<String>,
    /// 该模型是否支持图像输入（可选，缺省 `None`）。
    pub supports_images: Option<bool>,
}

impl ResolvedModel {
    fn from_detail(detail: &ModelDetail) -> Self {
        Self {
            id: detail.id.clone(),
            label: detail.display_label(),
            provider: detail.provider.clone(),
            provider_label: detail.provider_label.clone(),
            max_tokens: detail.max_tokens,
            max_output_tokens: detail.max_output_tokens,
            reasoning_efforts: detail.reasoning_efforts.clone(),
            supports_images: detail.supports_images,
        }
    }

    fn bare(id: String) -> Self {
        Self {
            label: id.clone(),
            id,
            provider: None,
            provider_label: None,
            max_tokens: None,
            max_output_tokens: None,
            reasoning_efforts: Vec::new(),
            supports_images: None,
        }
    }
}

/// 网关接入参数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gateway {
    /// 推理面根地址（无尾斜杠）。
    pub base: String,
    /// OpenAI 兼容地址（`<base>/v1`）。
    pub v1: String,
    /// MCP 地址（`<base>/mcp`）。
    pub mcp: String,
    /// 推理面 API Key（按 Agent 收窄范围）。
    pub key: Option<String>,
    /// 暴露给该 Agent 的模型别名（网关路由组）。
    pub models: Vec<String>,
    /// 可选的模型展示名、供应商来源与上下限元数据（由新版宿主经 `gateway.model_details` 传入）。
    pub model_details: Vec<ModelDetail>,
    /// 为该 Agent 配置的默认思考强度（可选，来自 `gateway.reasoning_effort`，缺省不写入）。
    pub reasoning_effort: Option<String>,
    /// 可选的 MCP 能力摘要描述（来自 `gateway.mcp_description`，供 Pi 等支持服务器描述的 Agent 写入 `mcp.json`）。
    pub mcp_description: Option<String>,
    /// 是否同步模型与路由配置（缺省 `true`）。
    pub sync_models: bool,
    /// 是否同步 MCP 聚合网关接入（缺省 `true`）。
    pub sync_mcp: bool,
    /// 是否为全权接管模式（`mode == "full_takeover"`；缺省 `false` 即合并共管）。
    pub full_takeover: bool,
}

impl Gateway {
    /// `Bearer <key>`。
    pub fn bearer(&self) -> Option<String> {
        self.key.as_ref().map(|k| format!("Bearer {k}"))
    }

    /// 返回按 `models` 顺序（缺省时按 `model_details` 顺序）归一化后的模型列表与最佳展示标签。
    ///
    /// 旧版 1.0 宿主仅传 `gateway.models` 时平滑回退为裸模型 ID，保持 100% 向后兼容。
    pub fn resolved_models(&self) -> Vec<ResolvedModel> {
        let mut used = vec![false; self.model_details.len()];
        let mut out = Vec::with_capacity(self.models.len().max(self.model_details.len()));
        for id in &self.models {
            let trimmed = id.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some((idx, detail)) = self
                .model_details
                .iter()
                .enumerate()
                .find(|(idx, d)| !used[*idx] && d.id == trimmed)
            {
                used[idx] = true;
                out.push(ResolvedModel::from_detail(detail));
            } else {
                out.push(ResolvedModel::bare(trimmed.to_string()));
            }
        }
        for (idx, detail) in self.model_details.iter().enumerate() {
            if !used[idx] && !detail.id.trim().is_empty() {
                out.push(ResolvedModel::from_detail(detail));
            }
        }
        out
    }
}

/// 一条键写入。
pub type Entry = (&'static [&'static str], Value);

/// 便捷构造（让字面量数组自动收窄成切片）。
pub fn entry(keys: &'static [&'static str], value: Value) -> Entry {
    (keys, value)
}

/// 一个结构化配置文件。
#[derive(Debug)]
pub struct Structured {
    /// 虚拟路径。
    pub path: &'static str,
    /// `toml` / `jsonc` / `yaml`。
    pub format: &'static str,
    /// 同步时写入的键。
    pub entries: fn(&Gateway) -> Vec<Entry>,
    /// 解绑时整体删除的键（只删 ZenPie 自己的条目）。
    pub owned: &'static [&'static [&'static str]],
}

/// 一个作用域（全局 / 项目）下的落点。
#[derive(Debug)]
pub struct Scope {
    /// 结构化配置。
    pub structured: &'static [Structured],
    /// 规则文件（Markdown 受管区块）。
    pub rules: Option<&'static str>,
    /// 技能根目录。
    pub skills: Option<&'static str>,
}

/// 一个 Agent 的接入描述。
#[derive(Debug)]
pub struct Profile {
    /// 插件 id（受管区块的所有者，必须与 `plugin.toml` 一致）。
    pub plugin_id: &'static str,
    /// Agent id（能力中心「给谁」维度的取值）。
    pub agent_id: &'static str,
    /// 展示名。
    pub label: &'static str,
    /// 可执行文件名。
    pub binary: &'static str,
    /// 全局配置。
    pub global: Scope,
    /// 项目级配置（`$WORKSPACE`）。
    pub workspace: Option<Scope>,
}

fn invalid(msg: impl Into<String>) -> PluginError {
    PluginError::invalid_input(msg)
}

fn parse_model_details(gw: &Value) -> Vec<ModelDetail> {
    let non_empty = |obj: &Map<String, Value>, key: &str| {
        obj.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let positive_u64 = |obj: &Map<String, Value>, key: &str| {
        obj.get(key).and_then(Value::as_u64).filter(|&v| v > 0)
    };
    let efforts_of = |obj: &Map<String, Value>| {
        obj.get("reasoning_efforts")
            .and_then(Value::as_array)
            .map(|arr| {
                let mut list = Vec::new();
                for v in arr {
                    if let Some(raw) = v.as_str() {
                        let norm = raw.trim().to_ascii_lowercase();
                        if !norm.is_empty() && !list.contains(&norm) {
                            list.push(norm);
                        }
                    }
                }
                list
            })
            .unwrap_or_default()
    };
    gw.get("model_details")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let obj = item.as_object()?;
                    let id = non_empty(obj, "id")?;
                    Some(ModelDetail {
                        id,
                        display_name: non_empty(obj, "display_name"),
                        provider: non_empty(obj, "provider"),
                        provider_label: non_empty(obj, "provider_label"),
                        max_tokens: positive_u64(obj, "max_tokens"),
                        max_output_tokens: positive_u64(obj, "max_output_tokens"),
                        reasoning_efforts: efforts_of(obj),
                        supports_images: obj.get("supports_images").and_then(Value::as_bool),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// 从输入解析网关参数。
pub fn gateway(input: &Value) -> Result<Gateway, PluginError> {
    let gw = input.get("gateway").unwrap_or(&Value::Null);
    let base = gw
        .get("base_url")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("缺少 gateway.base_url"))?
        .trim_end_matches('/')
        .to_string();
    if !(base.starts_with("http://") || base.starts_with("https://"))
        || base.chars().any(char::is_whitespace)
    {
        return Err(invalid(format!(
            "gateway.base_url {base:?} 不是 http(s) 地址"
        )));
    }
    let key = gw
        .get("api_key")
        .and_then(Value::as_str)
        .filter(|k| !k.is_empty())
        .map(str::to_string);
    if key
        .as_deref()
        .is_some_and(|k| k.chars().any(char::is_control))
    {
        return Err(invalid("gateway.api_key 含控制字符"));
    }
    let mut models: Vec<String> = gw
        .get("models")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let model_details = parse_model_details(gw);
    if models.is_empty() && !model_details.is_empty() {
        models = model_details.iter().map(|d| d.id.clone()).collect();
    }
    let reasoning_effort = gw
        .get("reasoning_effort")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    if reasoning_effort
        .as_deref()
        .is_some_and(|e| e.chars().any(char::is_control))
    {
        return Err(invalid("gateway.reasoning_effort 含控制字符"));
    }
    let mcp_description = match gw.get("mcp_description") {
        None | Some(Value::Null) => None,
        Some(Value::String(raw)) => {
            if raw
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
            {
                return Err(invalid("gateway.mcp_description 含控制字符"));
            }
            let norm = collapse_whitespace(raw);
            (!norm.is_empty()).then_some(norm)
        }
        Some(_) => return Err(invalid("gateway.mcp_description 必须是字符串")),
    };
    let sync_models = input
        .get("sync_models")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let sync_mcp = input
        .get("sync_mcp")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let full_takeover = match input.get("mode").and_then(Value::as_str).unwrap_or("merge") {
        "merge" => false,
        "full_takeover" => true,
        other => return Err(invalid(format!("未知接管模式 {other}"))),
    };
    Ok(Gateway {
        v1: format!("{base}/v1"),
        mcp: format!("{base}/mcp"),
        base,
        key,
        models,
        model_details,
        reasoning_effort,
        mcp_description,
        sync_models,
        sync_mcp,
        full_takeover,
    })
}

fn scope<'a>(p: &'a Profile, input: &Value) -> Result<&'a Scope, PluginError> {
    match input
        .get("scope")
        .and_then(Value::as_str)
        .unwrap_or("global")
    {
        "global" => Ok(&p.global),
        "workspace" => p
            .workspace
            .as_ref()
            .ok_or_else(|| invalid(format!("{} 不支持项目级同步", p.label))),
        other => Err(invalid(format!("未知作用域 {other}"))),
    }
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

fn skill_op(target: &str, name: &str, files: Map<String, Value>) -> Value {
    json!({"kind": "sync_skill", "name": name, "target": target, "files": files})
}

/// 把输入翻译成 `SyncPlan` JSON。`unsync` 为真时生成解绑计划。
pub fn plan(p: &Profile, input: &Value, unsync: bool) -> Result<Value, PluginError> {
    let scope = scope(p, input)?;
    let mut ops = Vec::new();
    let gw = if unsync { None } else { Some(gateway(input)?) };
    for s in scope.structured {
        let edits: Vec<Value> = match &gw {
            None => s.owned.iter().map(|k| json!({"keys": k})).collect(),
            Some(gw) => (s.entries)(gw)
                .into_iter()
                .map(|(k, v)| json!({"keys": k, "value": v}))
                .collect(),
        };
        if !edits.is_empty() {
            ops.push(json!({"kind": "edit_structured", "path": s.path, "format": s.format, "edits": edits}));
        }
    }
    if let Some(path) = scope.rules {
        match (unsync, input.get("rules")) {
            (true, _) | (false, Some(Value::Null)) => {
                ops.push(json!({"kind": "edit_managed_markdown", "path": path, "body": null}));
            }
            (false, Some(Value::String(body))) => {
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
                    ops.push(json!({"kind": "edit_managed_markdown", "path": path, "body": body}));
                }
            }
            (false, Some(other)) => return Err(invalid(format!("rules 必须是字符串：{other}"))),
            (false, None) => {}
        }
    }
    if let Some(target) = scope.skills {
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
                    .ok_or_else(|| invalid("skills[].name 缺失"))?;
                let files = s
                    .get("files")
                    .and_then(Value::as_object)
                    .filter(|f| !f.is_empty() && f.values().all(Value::is_string))
                    .ok_or_else(|| invalid(format!("技能 {name} 的 files 必须是非空的文本表")))?;
                active_names.push(name.to_string());
                ops.push(skill_op(target, name, files.clone()));
            }
            let dynamic_skills = parse_dynamic_skills(input)?;
            if !dynamic_skills.is_empty() && !active_names.iter().any(|n| n == ROUTER_SKILL_NAME) {
                let router_files = build_dynamic_skills_router(target, &dynamic_skills);
                active_names.push(ROUTER_SKILL_NAME.to_string());
                ops.push(skill_op(target, ROUTER_SKILL_NAME, router_files));
            }
        }
        removed.retain(|name| !active_names.iter().any(|active| active == name));
        removed.sort();
        removed.dedup();
        for name in removed {
            ops.push(skill_op(target, &name, Map::new()));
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
                ops.push(json!({"kind": "manage_owned_file", "path": path, "content": null}));
            }
        }
    }
    Ok(json!({"agent": p.plugin_id, "operations": ops}))
}

/// `list-agents`。
pub fn list_agents(p: &Profile) -> Value {
    json!([{
        "id": p.agent_id,
        "label": p.label,
        "binary": p.binary,
        "scopes": if p.workspace.is_some() { json!(["global", "workspace"]) } else { json!(["global"]) },
        "skills": p.global.skills.is_some(),
    }])
}

/// 设置页声明（GridCards 卡片抽屉）。
pub fn describe(p: &Profile) -> Value {
    let files: Vec<Value> = p
        .global
        .structured
        .iter()
        .map(|s| json!([s.path, s.format]))
        .chain(p.global.rules.map(|r| json!([r, "markdown"])))
        .collect();
    json!({
        "layout": "grid_cards",
        "nodes": [{"type": "section", "title": p.label, "children": [
            {"type": "key_value", "label": "工具标识", "value": p.agent_id},
            {"type": "key_value", "label": "检测命令", "value": p.binary},
            {"type": "table", "columns": ["配置文件", "格式"], "rows": files},
            {"type": "key_value", "label": "适用范围", "value": if p.workspace.is_some() { "全局 / 项目目录" } else { "全局" }}
        ]}]
    })
}

/// `detect`：只读探测二进制与全局配置文件是否存在。
///
/// 仅当本机真正探测到可执行文件（`binary.is_some()`）时才报告 `installed: true`；
/// 孤立残留或由第三方工具写入的配置文件仅通过 `configs` 回传作诊断信息，绝不误判为已安装。
#[cfg(target_arch = "wasm32")]
pub fn detect(p: &Profile, _args: &Value) -> Result<Value, PluginError> {
    use zenpie_plugin::guest::host;
    let binary = host::probe_binary(p.binary)?;
    let mut configs = Vec::new();
    let paths = p
        .global
        .structured
        .iter()
        .map(|s| s.path)
        .chain(p.global.rules);
    for path in paths {
        if host::path_exists(path)? {
            configs.push(path);
        }
    }
    Ok(json!({
        "agent": p.agent_id,
        "installed": binary.is_some(),
        "binary": binary,
        "configs": configs,
    }))
}

/// 原生目标没有宿主探测。
#[cfg(not(target_arch = "wasm32"))]
pub fn detect(_: &Profile, _: &Value) -> Result<Value, PluginError> {
    Err(PluginError::unsupported("detect 只在 Wasm 宿主中可用"))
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

fn normalize(p: &str) -> String {
    match p.strip_prefix("~/") {
        Some(rest) => format!("$HOME/{rest}"),
        None => p.to_string(),
    }
}

fn path_allowed(path: &str, entries: &[String]) -> bool {
    let path = normalize(path);
    entries.iter().any(|e| {
        let e = normalize(e);
        match e.strip_suffix("/**").or_else(|| e.strip_suffix("/*")) {
            Some(prefix) => path.starts_with(&format!("{prefix}/")),
            None => path == e,
        }
    })
}

/// 插件自检（原生单测用）：计划所有者与清单 `id` 一致；同步与解绑计划的每个写入路径都落在 `agent_paths` 内。
/// 宿主落盘前还会再复核一次，这里只是让清单与代码的不一致在插件仓 CI 就暴露。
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
            let plan = plan(p, &input, unsync).map_err(|e| e.message)?;
            for op in plan["operations"].as_array().into_iter().flatten() {
                let path = match op["kind"].as_str() {
                    Some("sync_skill") => format!(
                        "{}/{}/.zenpie-managed.json",
                        op["target"].as_str().unwrap_or_default(),
                        op["name"].as_str().unwrap_or_default()
                    ),
                    _ => op["path"].as_str().unwrap_or_default().to_string(),
                };
                if !path_allowed(&path, &entries) {
                    return Err(format!("{scope} 计划写入 {path}，不在 agent_paths 内"));
                }
            }
        }
    }
    Ok(())
}

/// 一行导出一个 agent 插件：`zenpie_plugins_kit::agent_plugin!(PROFILE);`
#[macro_export]
macro_rules! agent_plugin {
    ($profile:path) => {
        zenpie_plugin::abi_section!("agent-plugin");
        zenpie_plugin::export!("agent", "list-agents", __zenpie_list_agents);
        zenpie_plugin::export!("agent", "detect", __zenpie_detect);
        zenpie_plugin::export!("agent", "plan-sync", __zenpie_plan_sync);
        zenpie_plugin::export!("agent", "plan-unsync", __zenpie_plan_unsync);
        zenpie_plugin::export!("ui-decl", "describe", __zenpie_describe);
        zenpie_plugin::export!("ui-decl", "render-view", __zenpie_describe);
        zenpie_plugin::export!("ui-decl", "invoke-action", __zenpie_invoke_action);

        fn __zenpie_list_agents(
            _: zenpie_plugin::serde_json::Value,
        ) -> Option<zenpie_plugin::serde_json::Value> {
            zenpie_plugin::result(Ok($crate::agent::list_agents(&$profile)))
        }

        fn __zenpie_detect(
            args: zenpie_plugin::serde_json::Value,
        ) -> Option<zenpie_plugin::serde_json::Value> {
            zenpie_plugin::result($crate::agent::detect(&$profile, &args))
        }

        fn __zenpie_plan_sync(
            args: zenpie_plugin::serde_json::Value,
        ) -> Option<zenpie_plugin::serde_json::Value> {
            zenpie_plugin::result($crate::agent::plan(&$profile, &args["input"], false))
        }

        fn __zenpie_plan_unsync(
            args: zenpie_plugin::serde_json::Value,
        ) -> Option<zenpie_plugin::serde_json::Value> {
            zenpie_plugin::result($crate::agent::plan(&$profile, &args["input"], true))
        }

        fn __zenpie_describe(
            _: zenpie_plugin::serde_json::Value,
        ) -> Option<zenpie_plugin::serde_json::Value> {
            zenpie_plugin::result(Ok($crate::agent::describe(&$profile)))
        }

        #[cfg(all(test, not(target_arch = "wasm32")))]
        mod __zenpie_self_check {
            use super::*;

            #[test]
            fn manifest_whitelist_covers_every_planned_write() {
                $crate::agent::self_check(
                    &$profile,
                    include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/plugin.toml")),
                )
                .expect("插件自检");
            }
        }

        fn __zenpie_invoke_action(
            _: zenpie_plugin::serde_json::Value,
        ) -> Option<zenpie_plugin::serde_json::Value> {
            zenpie_plugin::result(Err(zenpie_plugin::PluginError::unsupported(
                "该 AI 工具接入插件无需单独操作，请在「AI 工具」页面一键同步配置",
            )))
        }
    };
}

#[cfg(test)]
mod tests {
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
        label: "X",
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
        // 规则缺省：不碰规则文件
        let plan = plan(&P, &json!({"gateway": {"base_url": "http://a"}}), false).expect("ok");
        assert_eq!(plan["operations"].as_array().map(Vec::len), Some(1));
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
}
