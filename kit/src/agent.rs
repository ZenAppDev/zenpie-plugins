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

mod backup;
mod helpers;
mod launch;
mod model_cleanup;
mod owned;

use std::collections::BTreeSet;

use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;

pub use backup::{BackupScope, MAX_TAKEOVER_BACKUP_BYTES, TakeoverBackup, TakeoverBackupKind};
pub use helpers::{
    ACTIVE_THINKING_EFFORTS, MCP_SERVERS_OWNED, active_thinking_efforts,
    build_pi_family_model_base, clamp_agent_thinking_level, extract_private_mcp_servers,
    http_mcp_server_entries, parse_jsonc, supported_thinking_levels,
};
pub use launch::LaunchSpec;
pub use model_cleanup::{
    ModelCleanup, is_zenpie_key, is_zenpie_url, jsonc_has_path, jsonc_str_at, jsonc_value_at,
    toml_has_table, toml_top_string, yaml_has_nested_key, yaml_nested_scalar, yaml_top_scalar,
};
pub use owned::{OwnedFile, OwnedFileAction};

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

    /// 按首次出现顺序去重归一化后的模型列表，防止重复模型 ID 污染 Agent 模型选择器。
    pub fn unique_resolved_models(&self) -> Vec<ResolvedModel> {
        let mut seen = BTreeSet::new();
        self.resolved_models()
            .into_iter()
            .filter(|m| seen.insert(m.id.clone()))
            .collect()
    }
}

/// 遵循「谁小为准」计算写入 Agent 模型配置的 `(context_window, max_output_tokens)`：
/// - `max_output_tokens` 绝不允许超过 `context_window`；
/// - 模型未显式声明 `max_output_tokens` 但 `context_window` 小于 Agent 默认输出上限
///   `default_output_cap` 时，显式将输出上限裁剪为 `context_window`。
pub fn clamp_token_limits(
    context: Option<u64>,
    output: Option<u64>,
    default_output_cap: u64,
) -> (Option<u64>, Option<u64>) {
    let ctx = context.filter(|&v| v > 0);
    let raw_out = output.filter(|&v| v > 0);
    let out = match (raw_out, ctx) {
        (Some(o), Some(c)) => Some(o.min(c)),
        (Some(o), None) => Some(o),
        (None, Some(c)) if c < default_output_cap => Some(c),
        (None, _) => None,
    };
    (ctx, out)
}

/// 判断思考强度列表是否包含目标档位（去空白、大小写不敏感）。
pub fn has_reasoning_effort(efforts: &[String], target: &str) -> bool {
    efforts
        .iter()
        .any(|e| e.trim().eq_ignore_ascii_case(target))
}

/// 标准线性思考强度档位顺序（从关闭到最高）。
pub const THINKING_LEVELS: [&str; 7] = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];

/// 将目标思考强度按模型真实支持档位裁剪：
/// 精确匹配优先，否则向上取最近支持档位，再否则向下取最近支持档位。
pub fn clamp_thinking_level(
    desired: &'static str,
    supported: &[&'static str],
) -> Option<&'static str> {
    if supported.is_empty() || supported.contains(&desired) {
        return Some(desired);
    }
    let idx = THINKING_LEVELS.iter().position(|&l| l == desired)?;
    for &cand in &THINKING_LEVELS[idx..] {
        if supported.contains(&cand) {
            return Some(cand);
        }
    }
    for &cand in THINKING_LEVELS[..idx].iter().rev() {
        if supported.contains(&cand) {
            return Some(cand);
        }
    }
    supported.first().copied()
}

/// 一条键写入。
pub type Entry = (&'static [&'static str], Value);

/// 便捷构造（让字面量数组自动收窄成切片）。
pub fn entry(keys: &'static [&'static str], value: Value) -> Entry {
    (keys, value)
}

/// 一个结构化配置文件。
#[derive(Debug, Clone, Copy)]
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
#[derive(Debug, Clone, Copy)]
pub struct Scope {
    /// 结构化配置。
    pub structured: &'static [Structured],
    /// 规则文件（Markdown 受管区块）。
    pub rules: Option<&'static str>,
    /// 技能根目录。
    pub skills: Option<&'static str>,
}

/// Agent 从系统钥匙串读取网关 API Key 的条目声明：同步模型时生成 `keychain` 操作，
/// service 固定为网关 `/v1` 地址，由宿主写入（macOS 为 Internet Password，server = service）。
/// 不再同步模型或解绑时，宿主按自己的写入记录删除条目，插件不用声明。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeychainSpec {
    /// 条目账号（Zed 为 `"Bearer"`）。
    pub account: &'static str,
    /// 免授权读取条目的 App bundle id（macOS 钥匙串 ACL）。
    pub trusted_apps: &'static [&'static str],
}

/// Agent 专用 API Key 交付与提示元数据（供桌面端去硬编码，如 Zed 独立密钥库交付）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuthDeliverySpec {
    /// 交付机制类型（如 `"desktop_key_store"`）。
    pub kind: &'static str,
    /// 分配给该 Agent 的密钥命名标识（如 `"zed"`）。
    pub agent_key_id: &'static str,
    /// 可选的系统钥匙串条目（同步时由宿主写入 API Key）。
    pub keychain: Option<KeychainSpec>,
    /// 同步完成或详情页展示给用户的简短提示文本。
    pub notice: &'static str,
}

impl AuthDeliverySpec {
    /// 转为规范 JSON 对象。
    pub fn to_json(&self) -> Value {
        json!({
            "kind": self.kind,
            "agent_key_id": self.agent_key_id,
            "notice": self.notice,
        })
    }
}

/// 一个 Agent 的接入描述。
#[derive(Debug, Clone, Copy)]
pub struct Profile {
    /// 插件 id（受管区块的所有者，必须与 `plugin.toml` 一致）。
    pub plugin_id: &'static str,
    /// Agent id（能力中心「给谁」维度的取值）。
    pub agent_id: &'static str,
    /// 展示名。
    pub label: &'static str,
    /// 紧凑短展示名（矩阵列头 / 窄标签用，可选；缺省或空白时在 `list_agents` 中回退 `label`）。
    pub short_label: Option<&'static str>,
    /// 历史或非规范别名列表（供宿主 / 桌面端归一化映射到 `agent_id`，如 `["oh-my-pi"]`）。
    pub aliases: &'static [&'static str],
    /// 可执行文件名。
    pub binary: &'static str,
    /// 非 PATH 目录下的补充可执行文件探测路径（供宿主检测未加入 PATH 的安装位置）。
    pub probe_paths: &'static [&'static str],
    /// 可选的独立 API Key 交付声明（如 Zed 需由桌面端保存并提示填入）。
    pub auth_delivery: Option<AuthDeliverySpec>,
    /// 可选的声明式启动包装元数据（供宿主 Shell 自动接管与 `zenpie agent run|env` 使用）。
    pub launch: Option<LaunchSpec>,
    /// 全局配置。
    pub global: Scope,
    /// 项目级配置（`$WORKSPACE`）。
    pub workspace: Option<Scope>,
    /// 覆盖本地（`full_takeover`）时若存在则改名备份的遗留/冲突配置文件列表。
    pub takeover_backups: &'static [TakeoverBackup],
    /// 插件独立管理的整文件列表（通过 `manage_owned_file` 写入、解绑时删除）。
    pub owned_files: &'static [OwnedFile],
    /// 关闭「同步模型配置」（`sync_models == false`）时的结构化模型键清理规则。
    pub model_cleanups: &'static [ModelCleanup],
}

impl Profile {
    /// 安全的元数据默认值（供外部或社区插件通过 `..Profile::DEFAULTS` 仅填写核心字段）。
    pub const DEFAULTS: Self = Self {
        plugin_id: "",
        agent_id: "",
        label: "",
        short_label: None,
        aliases: &[],
        binary: "",
        probe_paths: &[],
        auth_delivery: None,
        launch: None,
        global: Scope {
            structured: &[],
            rules: None,
            skills: None,
        },
        workspace: None,
        takeover_backups: &[],
        owned_files: &[],
        model_cleanups: &[],
    };

    /// 返回该 Agent 支持的全部规则文件路径（全局 + 项目级去重）。
    pub fn rules_paths(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if let Some(r) = self.global.rules {
            out.push(r);
        }
        if let Some(ws) = self.workspace
            && let Some(r) = ws.rules
            && !out.contains(&r)
        {
            out.push(r);
        }
        out
    }

    /// 返回生效的短展示名：优先采用去空白后的 `short_label`，否则回退 `label`。
    pub fn effective_short_label(&self) -> &'static str {
        self.short_label
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(self.label)
    }

    /// 返回清洗并去重后的别名列表（忽略空白以及与 `agent_id` 大小写相同的项）。
    pub fn normalized_aliases(&self) -> Vec<&'static str> {
        let mut out: Vec<&'static str> = Vec::new();
        for raw in self.aliases {
            let trimmed = raw.trim();
            if trimmed.is_empty()
                || trimmed.eq_ignore_ascii_case(self.agent_id)
                || out
                    .iter()
                    .any(|existing| existing.eq_ignore_ascii_case(trimmed))
            {
                continue;
            }
            out.push(trimmed);
        }
        out
    }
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

fn scope<'a>(p: &'a Profile, input: &Value) -> Result<(BackupScope, &'a Scope), PluginError> {
    match input
        .get("scope")
        .and_then(Value::as_str)
        .unwrap_or("global")
    {
        "global" => Ok((BackupScope::Global, &p.global)),
        "workspace" => p
            .workspace
            .as_ref()
            .map(|ws| (BackupScope::Workspace, ws))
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
///
/// 在 Wasm 宿主运行时会自动通过 `host-local-probe` 检测 `takeover_backups` 声明的冲突文件；
/// 原生目标单测默认不读盘（如需测试改名备份分支，请使用 [`plan_with_reader`]）。
pub fn plan(p: &Profile, input: &Value, unsync: bool) -> Result<Value, PluginError> {
    #[cfg(target_arch = "wasm32")]
    {
        plan_with_reader(p, input, unsync, backup::read_file_wasm)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        plan_with_reader(p, input, unsync, |_| Ok(None))
    }
}

/// 带自定义只读文件读取器的 `SyncPlan` 生成函数（供原生单测验证覆盖本地改名备份逻辑）。
pub fn plan_with_reader<F>(
    p: &Profile,
    input: &Value,
    unsync: bool,
    mut read_file: F,
) -> Result<Value, PluginError>
where
    F: FnMut(&str) -> Result<Option<String>, PluginError>,
{
    let (backup_scope, scope) = scope(p, input)?;
    let mut ops = Vec::new();
    let gw = if unsync { None } else { Some(gateway(input)?) };
    owned::append_owned_file_ops(
        p.owned_files,
        backup_scope,
        gw.as_ref(),
        &mut ops,
        &mut read_file,
    )?;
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
    model_cleanup::append_model_cleanup_ops(
        p.model_cleanups,
        backup_scope,
        gw.as_ref(),
        &mut ops,
        &mut read_file,
    )?;
    backup::append_takeover_backup_ops(
        p.takeover_backups,
        backup_scope,
        gw.as_ref(),
        &mut ops,
        &mut read_file,
    )?;
    if let (Some(gw), Some(kc)) = (&gw, p.auth_delivery.and_then(|a| a.keychain))
        && gw.sync_models
        && let Some(key) = &gw.key
    {
        ops.push(json!({
            "kind": "keychain",
            "service": gw.v1,
            "account": kc.account,
            "value": key,
            "trusted_apps": kc.trusted_apps,
        }));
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
    let mut entry = json!({
        "id": p.agent_id,
        "label": p.label,
        "short_label": p.effective_short_label(),
        "aliases": p.normalized_aliases(),
        "binary": p.binary,
        "probe_paths": p.probe_paths,
        "scopes": if p.workspace.is_some() { json!(["global", "workspace"]) } else { json!(["global"]) },
        "skills": p.global.skills.is_some(),
        "skills_dir": p.global.skills,
        "rules_paths": p.rules_paths(),
    });
    if let Some(delivery) = &p.auth_delivery {
        entry["auth_delivery"] = delivery.to_json();
    }
    if let Some(launch) = &p.launch {
        entry["launch"] = launch.to_json();
    }
    Value::Array(vec![entry])
}

/// 设置页声明（GridCards 卡片抽屉）。
pub fn describe(p: &Profile) -> Value {
    let files: Vec<Value> = p
        .owned_files
        .iter()
        .filter(|o| o.scope == BackupScope::Global)
        .map(|o| json!([o.path, o.format]))
        .chain(
            p.global
                .structured
                .iter()
                .map(|s| json!([s.path, s.format])),
        )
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

/// `detect`：只读探测二进制、全局配置文件、规则路径、技能目录及现有私有 MCP 名称列表。
///
/// 仅当本机真正探测到可执行文件（`binary.is_some()`）时才报告 `installed: true`；
/// 孤立残留或由第三方工具写入的配置文件仅通过 `configs` 回传作诊断信息，绝不误判为已安装。
#[cfg(target_arch = "wasm32")]
pub fn detect(p: &Profile, _args: &Value) -> Result<Value, PluginError> {
    use zenpie_plugin::guest::host;
    const MAX_INSPECT_BYTES: u32 = 256 * 1024;
    let binary = host::probe_binary(p.binary)?;
    let mut configs = Vec::new();
    let mut private_mcp = BTreeSet::new();
    for o in p
        .owned_files
        .iter()
        .filter(|o| o.scope == BackupScope::Global)
    {
        for path in [Some(o.path), o.base_path].into_iter().flatten() {
            if host::path_exists(path)? && !configs.contains(&path) {
                configs.push(path);
            }
        }
    }
    for s in p.global.structured {
        if host::path_exists(s.path)? {
            configs.push(s.path);
            if let Ok(Some(raw)) = host::read_text_file(s.path, MAX_INSPECT_BYTES) {
                private_mcp.extend(extract_private_mcp_servers(s.format, &raw));
            }
        }
    }
    for b in p
        .takeover_backups
        .iter()
        .filter(|b| b.scope == BackupScope::Global)
    {
        if host::path_exists(b.path)? {
            if !configs.contains(&b.path) {
                configs.push(b.path);
            }
            if let Some(fmt) = b.inspect_format
                && let Ok(Some(raw)) = host::read_text_file(b.path, MAX_INSPECT_BYTES)
            {
                private_mcp.extend(extract_private_mcp_servers(fmt, &raw));
            }
        }
    }
    if let Some(path) = p.global.rules
        && host::path_exists(path)?
    {
        configs.push(path);
    }
    let private_mcp_servers: Vec<String> = private_mcp.into_iter().collect();
    Ok(json!({
        "agent": p.agent_id,
        "installed": binary.is_some(),
        "binary": binary,
        "probe_paths": p.probe_paths,
        "configs": configs,
        "private_mcp_servers": private_mcp_servers,
        "rules_paths": p.rules_paths(),
        "skills_dir": p.global.skills,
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
    if let Some(path) = p.launch.and_then(|l| l.config_path)
        && !path_allowed(path, &entries)
    {
        return Err(format!("启动配置路径 {path} 不在 agent_paths 内"));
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
mod tests;
