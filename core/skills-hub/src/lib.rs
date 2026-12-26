//! `skills-hub`：唯一 Skills 总控（`skills` 独占槽位）。
//!
//! 设置（模块 `default`）：
//!
//! ```json
//! {
//!   "skills": [
//!     {
//!       "id": "pdf",
//!       "name": "PDF",
//!       "summary": "读写 PDF",
//!       "origin": "remote",
//!       "path": "pdf"
//!     }
//!   ],
//!   "assignments": [{"id": "pdf", "targets": {"mode": "specific", "agents": ["claude"]}, "load_mode": "static"}]
//! }
//! ```
//!
//! - `list-index(scope)`：按 `scope.agent` 过滤可见技能，返回 L1 轻索引（id / 名称 / 一句话 / 静动态）；
//!   静态技能在未内联 `files` 时经只读虚拟根 `$ZENPIE_SKILLS/<path>/...` 按需读取文件表，供 Agent 插件
//!   `plan-sync` 落成受管副本；动态技能不读磁盘正文，仅返回索引；
//! - `load-skill(id)`：L2 `SKILL.md` 正文（优先兼容内联 `files`，缺省时经 `$ZENPIE_SKILLS/<path>/SKILL.md` 懒读）；
//! - `load-asset(id, rel)`：L3 附属文件（Base64；优先兼容内联 `files`，缺省时经 `$ZENPIE_SKILLS/<path>/<rel>` 懒读）。
//!
//! 没有 `assignments` 条目的技能默认对全部 Agent 静态可见（与能力中心「加载什么」的默认值一致）。

pub mod discovery;

use serde_json::{Map, Value, json};
use zenpie_decl::{Assignment, LoadMode, Targets, assignments_of};
use zenpie_plugin::{PluginError, result};

/// 插件自身版本（与 `plugin.toml` 的 `version` 保持同步）。
pub const PLUGIN_VERSION: &str = "0.0.8";

/// 只读技能库虚拟根（由 `zenpie-agent` 的 `FsLocalProbe` 映射至 `<data>/skills/`）。
pub const SKILLS_VIRTUAL_ROOT: &str = "$ZENPIE_SKILLS";
/// 单次读取单个技能文件的字节上限（4 MiB）。
const MAX_SKILL_FILE_BYTES: u32 = 4 * 1024 * 1024;
/// 单个静态技能汇总文件表的总字节上限（12 MiB，留出 JSON 与 ABI 16 MiB 余量）。
const MAX_STATIC_SKILL_BYTES: usize = 12 * 1024 * 1024;
/// 单个静态技能最多遍历文件数。
const MAX_STATIC_SKILL_FILES: usize = 256;
/// 静态技能目录最大递归深度。
const MAX_DIR_DEPTH: usize = 8;

pub trait SkillProbe {
    fn list_dir(&self, virtual_path: &str) -> Result<Vec<String>, PluginError>;
    fn read_text_file(
        &self,
        virtual_path: &str,
        max_bytes: u32,
    ) -> Result<Option<String>, PluginError>;
    fn read_bytes(
        &self,
        virtual_path: &str,
        max_bytes: u32,
    ) -> Result<Option<Vec<u8>>, PluginError> {
        self.read_text_file(virtual_path, max_bytes)
            .map(|opt| opt.map(String::into_bytes))
    }
}

/// 空探测实现（仅使用内联 `files`，供纯内联单测和兼容旧调用方使用）。
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopProbe;

impl SkillProbe for NoopProbe {
    fn list_dir(&self, _virtual_path: &str) -> Result<Vec<String>, PluginError> {
        Ok(Vec::new())
    }

    fn read_text_file(
        &self,
        _virtual_path: &str,
        _max_bytes: u32,
    ) -> Result<Option<String>, PluginError> {
        Ok(None)
    }
}

/// 一个技能元数据条目（可选携带向后兼容的内联 `files`）。
#[derive(Debug, Clone, PartialEq)]
pub struct Skill {
    /// id（也是落盘目录名）。
    pub id: String,
    /// 展示名。
    pub name: String,
    /// 一句话说明（L1）。
    pub summary: String,
    /// 来源类别（`"remote"` 或 `"local"`）。
    pub origin: String,
    /// 相对于 `<data>/skills/` 的规范 POSIX 路径（如 `"pdf"` 或 `"local/pdf"`）。
    pub path: String,
    /// 来源元数据（原样透传给调用方）。
    pub source: Value,
    /// 向后兼容的内联 `相对路径 → 文本`（新宿主下为空，正文按需从 `$ZENPIE_SKILLS/` 读取）。
    pub files: Map<String, Value>,
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && !id.starts_with('.')
        && !id.ends_with('.')
        && !id.contains("..")
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn valid_rel_segment(seg: &str) -> bool {
    !seg.is_empty()
        && seg != "."
        && seg != ".."
        && !seg.contains('\\')
        && !seg.contains('/')
        && !seg.contains(':')
        && !seg.chars().any(char::is_control)
}

/// 校验并归一化技能目录或技能内部文件的 POSIX 相对路径。
pub fn normalize_rel_path(raw: &str, max_depth: usize) -> Result<String, PluginError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('/')
        || trimmed.starts_with('\\')
        || trimmed.contains('\\')
        || trimmed.contains(':')
    {
        return Err(PluginError::invalid_input(format!(
            "技能路径 `{raw}` 必须是安全的 POSIX 相对路径"
        )));
    }
    let parts: Vec<&str> = trimmed.split('/').collect();
    if parts.is_empty() || parts.len() > max_depth || !parts.iter().all(|p| valid_rel_segment(p)) {
        return Err(PluginError::invalid_input(format!(
            "技能路径 `{raw}` 包含非法路径段或层级过深"
        )));
    }
    Ok(parts.join("/"))
}

fn virtual_skill_root(skill: &Skill) -> String {
    format!("{SKILLS_VIRTUAL_ROOT}/{}", skill.path)
}

fn virtual_skill_file(skill: &Skill, rel_file: &str) -> Result<String, PluginError> {
    let norm = normalize_rel_path(rel_file, 16)?;
    Ok(format!("{SKILLS_VIRTUAL_ROOT}/{}/{norm}", skill.path))
}

/// 设置里的全部合法技能（纯函数）。
pub fn skills(settings: &Value) -> Vec<Skill> {
    settings
        .get("skills")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|s| {
            let id = s.get("id")?.as_str()?.trim().to_string();
            if !valid_id(&id) {
                return None;
            }
            let files = s
                .get("files")
                .and_then(Value::as_object)
                .filter(|f| f.values().all(Value::is_string))
                .cloned()
                .unwrap_or_default();
            let origin = s
                .get("origin")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|o| !o.is_empty())
                .unwrap_or("local")
                .to_string();
            let path = s
                .get("path")
                .and_then(Value::as_str)
                .and_then(|p| normalize_rel_path(p, MAX_DIR_DEPTH).ok())
                .unwrap_or_else(|| {
                    if origin == "remote" {
                        id.clone()
                    } else {
                        format!("local/{id}")
                    }
                });
            let source = s
                .get("source")
                .cloned()
                .filter(|v| !v.is_null())
                .unwrap_or_else(|| json!({"kind": origin}));
            Some(Skill {
                name: s
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|n| !n.is_empty())
                    .unwrap_or(&id)
                    .to_string(),
                summary: s
                    .get("summary")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                id,
                origin,
                path,
                source,
                files,
            })
        })
        .collect()
}

fn assignment<'a>(list: &'a [Assignment], id: &str) -> Option<&'a Assignment> {
    list.iter().find(|a| a.id == id)
}

fn collect_skill_dir_files(
    probe: &impl SkillProbe,
    base_virtual: &str,
    prefix: &str,
    depth: usize,
    remaining_bytes: &mut usize,
    out: &mut Map<String, Value>,
) {
    if depth >= MAX_DIR_DEPTH || out.len() >= MAX_STATIC_SKILL_FILES {
        return;
    }
    let dir_virtual = if prefix.is_empty() {
        base_virtual.to_string()
    } else {
        format!("{base_virtual}/{prefix}")
    };
    let Ok(entries) = probe.list_dir(&dir_virtual) else {
        return;
    };
    for name in entries {
        if out.len() >= MAX_STATIC_SKILL_FILES {
            break;
        }
        if name.starts_with('.') || !valid_rel_segment(&name) {
            continue;
        }
        let rel = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        let child_virtual = format!("{base_virtual}/{rel}");
        // 先尝试按文本文件读取；若目标为子目录，宿主返回读取错误，再递归遍历子目录。
        match probe.read_text_file(&child_virtual, MAX_SKILL_FILE_BYTES) {
            Ok(Some(text)) => {
                if text.len() <= *remaining_bytes {
                    *remaining_bytes -= text.len();
                    out.insert(rel, Value::String(text));
                }
            }
            Ok(None) => {}
            Err(_) => {
                collect_skill_dir_files(probe, base_virtual, &rel, depth + 1, remaining_bytes, out);
            }
        }
    }
}

fn resolve_static_files(skill: &Skill, probe: &impl SkillProbe) -> Map<String, Value> {
    if !skill.files.is_empty() {
        return skill.files.clone();
    }
    let mut out = Map::new();
    let mut remaining = MAX_STATIC_SKILL_BYTES;
    collect_skill_dir_files(
        probe,
        &virtual_skill_root(skill),
        "",
        0,
        &mut remaining,
        &mut out,
    );
    out
}

/// L1 索引（带只读本地探测）：`scope.agent` 缺省时只返回全局可见的技能。
pub fn list_index_with(settings: &Value, scope: &Value, probe: &impl SkillProbe) -> Value {
    let agent = scope.get("agent").and_then(Value::as_str);
    let assigned = assignments_of(settings);
    let items: Vec<Value> = skills(settings)
        .into_iter()
        .filter_map(|s| {
            let (visible, mode) = match assignment(&assigned, &s.id) {
                Some(a) => (a.visible_to(agent), a.load_mode),
                None => (true, LoadMode::Static),
            };
            if !visible {
                return None;
            }
            let mut item = json!({
                "id": s.id,
                "name": s.name,
                "summary": s.summary,
                "origin": s.origin,
                "path": s.path,
                "source": s.source,
                "load_mode": mode,
            });
            if mode == LoadMode::Static {
                item["files"] = Value::Object(resolve_static_files(&s, probe));
            }
            Some(item)
        })
        .collect();
    json!({"skills": items})
}

/// L1 索引（纯函数，仅读取设置内联 `files`）。
pub fn list_index(settings: &Value, scope: &Value) -> Value {
    list_index_with(settings, scope, &NoopProbe)
}

/// L2 正文（优先读内联 `files["SKILL.md"]`，缺省时经 `$ZENPIE_SKILLS/<path>/SKILL.md` 懒读）。
pub fn load_skill_with(
    settings: &Value,
    id: &str,
    probe: &impl SkillProbe,
) -> Result<Value, PluginError> {
    let s = skills(settings)
        .into_iter()
        .find(|s| s.id == id)
        .ok_or_else(|| PluginError::invalid_input(format!("技能 {id} 不存在")))?;
    let body = if let Some(inline) = s.files.get("SKILL.md").and_then(Value::as_str) {
        inline.to_string()
    } else {
        let vpath = virtual_skill_file(&s, "SKILL.md")?;
        probe
            .read_text_file(&vpath, MAX_SKILL_FILE_BYTES)?
            .unwrap_or_default()
    };
    Ok(json!({
        "id": s.id,
        "name": s.name,
        "origin": s.origin,
        "path": s.path,
        "body": body,
    }))
}

/// L2 正文（纯函数，仅读取设置内联 `files`）。
pub fn load_skill(settings: &Value, id: &str) -> Result<Value, PluginError> {
    load_skill_with(settings, id, &NoopProbe)
}

pub fn load_asset_with(
    settings: &Value,
    id: &str,
    rel: &str,
    probe: &impl SkillProbe,
) -> Result<Value, PluginError> {
    let norm_rel = normalize_rel_path(rel, 16)?;
    let s = skills(settings)
        .into_iter()
        .find(|s| s.id == id)
        .ok_or_else(|| PluginError::invalid_input(format!("技能 {id} 不存在")))?;
    let bytes = if let Some(inline) = s
        .files
        .get(&norm_rel)
        .or_else(|| s.files.get(rel))
        .and_then(Value::as_str)
    {
        inline.as_bytes().to_vec()
    } else {
        let vpath = virtual_skill_file(&s, &norm_rel)?;
        probe
            .read_bytes(&vpath, MAX_SKILL_FILE_BYTES)?
            .ok_or_else(|| PluginError::invalid_input(format!("技能 {id} 没有文件 {norm_rel}")))?
    };
    Ok(json!(zenpie_plugins_kit::b64_encode(&bytes)))
}

/// L3 附属文件（纯函数，仅读取设置内联 `files`）。
pub fn load_asset(settings: &Value, id: &str, rel: &str) -> Result<Value, PluginError> {
    load_asset_with(settings, id, rel, &NoopProbe)
}

/// 设置页声明（MasterDetail + `zenpie-decl 1.1` `status` / `actions`）。
pub fn describe(settings: &Value) -> Value {
    let all_skills = skills(settings);
    let total = all_skills.len();
    let remote = all_skills.iter().filter(|s| s.origin == "remote").count();
    let local = total.saturating_sub(remote);
    let assigned = assignments_of(settings);
    let rows: Vec<Value> = all_skills
        .iter()
        .map(|s| {
            let (who, mode) = match assignment(&assigned, &s.id) {
                Some(a) => {
                    let who = match &a.targets {
                        Targets::Global => "全局默认".to_string(),
                        Targets::Specific { agents } => format!("{} 款工具", agents.len()),
                        _ => "—".to_string(),
                    };
                    (who, a.load_mode)
                }
                None => ("全局默认".to_string(), LoadMode::Static),
            };
            let mode_label = if mode == LoadMode::Dynamic {
                "按需加载"
            } else {
                "常驻加载"
            };
            json!([s.name, s.summary, who, mode_label])
        })
        .collect();
    json!({
        "layout": "master_detail",
        "nodes": [{"type": "section", "title": "已添加技能", "children": [
            {"type": "table", "columns": ["技能名称", "简介", "可用工具", "加载方式"], "rows": rows}
        ]}],
        "status": {
            "summary": format!("已管理 {total} 项技能 · 远程 {remote} · 本机 {local}"),
            "tone": if total == 0 { "neutral" } else { "ok" },
            "items": [
                {
                    "label": "技能总数",
                    "value": total.to_string(),
                    "tone": if total == 0 { "neutral" } else { "ok" },
                    "mono": true
                },
                {
                    "label": "远程技能",
                    "value": remote.to_string(),
                    "tone": "neutral",
                    "mono": true
                },
                {
                    "label": "本机技能",
                    "value": local.to_string(),
                    "tone": "neutral",
                    "mono": true
                }
            ],
            "notices": []
        },
        "actions": [
            {
                "id": "paste_skill_import",
                "label": "粘贴导入技能",
                "description": "解析 GitHub 仓库简写、树路径链接或 CLI 安装命令并导入技能。",
                "style": "default",
                "inputs": [
                    {
                        "key": "raw",
                        "label": "粘贴技能仓库地址或命令",
                        "kind": { "type": "multiline_text" },
                        "required": true,
                        "placeholder": "例如 owner/repo、https://github.com/owner/repo 或 npx skills add owner/repo",
                        "description": "支持 GitHub 仓库简写、完整树路径 URL 或 CLI 安装命令"
                    }
                ]
            },
            {
                "id": "import_skill_repo",
                "label": "导入 GitHub 技能仓库",
                "description": "从指定 GitHub 仓库发现并审阅 SKILL.md 技能。",
                "style": "primary",
                "inputs": [
                    {
                        "key": "repository",
                        "label": "GitHub 仓库",
                        "kind": { "type": "text" },
                        "required": true,
                        "placeholder": "owner/repo 或 https://github.com/owner/repo"
                    },
                    {
                        "key": "skill",
                        "label": "指定技能名（可选）",
                        "kind": { "type": "text" },
                        "placeholder": "留空则浏览仓库内全部技能"
                    }
                ]
            }
        ]
    })
}

zenpie_plugin::abi_section!("skills-hub-plugin");
zenpie_plugin::export!("skills-hub", "list-index", wasm_list_index);
zenpie_plugin::export!("skills-hub", "load-skill", wasm_load_skill);
zenpie_plugin::export!("skills-hub", "load-asset", wasm_load_asset);
zenpie_plugin::export!("ui-decl", "describe", wasm_describe);
zenpie_plugin::export!("ui-decl", "render-view", wasm_describe);
zenpie_plugin::export!("ui-decl", "invoke-action", wasm_invoke_action);

#[cfg(target_arch = "wasm32")]
struct WasmProbe;

#[cfg(target_arch = "wasm32")]
impl SkillProbe for WasmProbe {
    fn list_dir(&self, virtual_path: &str) -> Result<Vec<String>, PluginError> {
        zenpie_plugin::guest::host::list_dir(virtual_path)
    }

    fn read_text_file(
        &self,
        virtual_path: &str,
        max_bytes: u32,
    ) -> Result<Option<String>, PluginError> {
        zenpie_plugin::guest::host::read_text_file(virtual_path, max_bytes)
    }
}

#[cfg(target_arch = "wasm32")]
fn probe() -> WasmProbe {
    WasmProbe
}

#[cfg(not(target_arch = "wasm32"))]
fn probe() -> NoopProbe {
    NoopProbe
}

#[cfg(target_arch = "wasm32")]
fn conf() -> Value {
    zenpie_plugins_kit::wasm::settings("default")
}

#[cfg(not(target_arch = "wasm32"))]
fn conf() -> Value {
    Value::Null
}

fn wasm_list_index(args: Value) -> Option<Value> {
    result(Ok(list_index_with(&conf(), &args["scope"], &probe())))
}

fn wasm_load_skill(args: Value) -> Option<Value> {
    result(load_skill_with(
        &conf(),
        args["skill-id"].as_str().unwrap_or_default(),
        &probe(),
    ))
}

fn wasm_load_asset(args: Value) -> Option<Value> {
    result(load_asset_with(
        &conf(),
        args["skill-id"].as_str().unwrap_or_default(),
        args["rel-path"].as_str().unwrap_or_default(),
        &probe(),
    ))
}

fn wasm_describe(_: Value) -> Option<Value> {
    result(Ok(describe(&conf())))
}

fn wasm_invoke_action(args: Value) -> Option<Value> {
    result(discovery::invoke_action_wasm(&args))
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::collections::BTreeMap;

    use super::*;

    struct MemoryProbe {
        dirs: BTreeMap<String, Vec<String>>,
        files: BTreeMap<String, String>,
        reads: Cell<usize>,
    }

    impl MemoryProbe {
        fn new() -> Self {
            Self {
                dirs: BTreeMap::new(),
                files: BTreeMap::new(),
                reads: Cell::new(0),
            }
        }

        fn with_dir(mut self, path: &str, entries: &[&str]) -> Self {
            self.dirs.insert(
                path.to_string(),
                entries.iter().map(|s| (*s).to_string()).collect(),
            );
            self
        }

        fn with_file(mut self, path: &str, body: &str) -> Self {
            self.files.insert(path.to_string(), body.to_string());
            self
        }
    }

    impl SkillProbe for MemoryProbe {
        fn list_dir(&self, virtual_path: &str) -> Result<Vec<String>, PluginError> {
            Ok(self.dirs.get(virtual_path).cloned().unwrap_or_default())
        }

        fn read_text_file(
            &self,
            virtual_path: &str,
            _max_bytes: u32,
        ) -> Result<Option<String>, PluginError> {
            self.reads.set(self.reads.get() + 1);
            if self.dirs.contains_key(virtual_path) {
                return Err(PluginError::internal("path is a directory"));
            }
            Ok(self.files.get(virtual_path).cloned())
        }
    }

    fn settings() -> Value {
        json!({
            "skills": [
                {"id": "pdf", "name": "PDF", "summary": "读写 PDF", "files": {"SKILL.md": "# pdf", "a.sh": "echo"}},
                {"id": "web", "summary": "检索", "files": {"SKILL.md": "# web"}},
                {"id": "free", "files": {"SKILL.md": "# free"}},
                {"id": "../bad", "files": {"SKILL.md": "x"}}
            ],
            "assignments": [
                {"id": "pdf", "targets": {"mode": "specific", "agents": ["claude"]}, "load_mode": "static"},
                {"id": "web", "load_mode": "dynamic"}
            ]
        })
    }

    #[test]
    fn index_filters_by_agent_and_mode() {
        let idx = list_index(&settings(), &json!({"agent": "claude"}));
        let items = idx["skills"].as_array().expect("skills");
        let ids: Vec<&str> = items.iter().filter_map(|s| s["id"].as_str()).collect();
        assert_eq!(ids, ["pdf", "web", "free"]);
        assert_eq!(items[0]["files"]["a.sh"], "echo", "静态技能带完整文件");
        assert!(items[1].get("files").is_none(), "动态技能只给索引");
        assert_eq!(items[1]["load_mode"], "dynamic");

        let codex = list_index(&settings(), &json!({"agent": "codex"}));
        let ids: Vec<&str> = codex["skills"]
            .as_array()
            .expect("skills")
            .iter()
            .filter_map(|s| s["id"].as_str())
            .collect();
        assert_eq!(ids, ["web", "free"]);
    }

    #[test]
    fn progressive_loading() {
        assert_eq!(load_skill(&settings(), "pdf").expect("l2")["body"], "# pdf");
        assert_eq!(
            load_asset(&settings(), "pdf", "a.sh").expect("l3"),
            json!(zenpie_plugins_kit::b64_encode(b"echo"))
        );
        assert!(load_skill(&settings(), "../bad").is_err());
        assert!(load_asset(&settings(), "pdf", "nope").is_err());
        assert!(load_asset(&settings(), "pdf", "../secret").is_err());
    }

    #[test]
    fn lazy_reads_from_zenpie_skills_virtual_root() {
        let meta_settings = json!({
            "skills": [
                {"id": "pdf", "name": "PDF", "summary": "读写 PDF", "origin": "remote", "path": "pdf"},
                {"id": "notes", "name": "Notes", "summary": "私有笔记", "origin": "local", "path": "local/notes"}
            ],
            "assignments": [
                {"id": "pdf", "targets": {"mode": "specific", "agents": ["claude"]}, "load_mode": "static"},
                {"id": "notes", "targets": {"mode": "global"}, "load_mode": "dynamic"}
            ]
        });
        let probe = MemoryProbe::new()
            .with_dir("$ZENPIE_SKILLS/pdf", &["SKILL.md", "scripts", ".hidden"])
            .with_dir("$ZENPIE_SKILLS/pdf/scripts", &["run.sh"])
            .with_file("$ZENPIE_SKILLS/pdf/SKILL.md", "# Lazy PDF")
            .with_file("$ZENPIE_SKILLS/pdf/scripts/run.sh", "echo ok")
            .with_file("$ZENPIE_SKILLS/local/notes/SKILL.md", "# Private Notes")
            .with_file("$ZENPIE_SKILLS/local/notes/ref.md", "details");

        // Dynamic-only agent (codex) performs ZERO disk reads on list_index.
        let codex = list_index_with(&meta_settings, &json!({"agent": "codex"}), &probe);
        assert_eq!(probe.reads.get(), 0, "动态技能列表不得触发磁盘读取");
        let codex_items = codex["skills"].as_array().expect("codex skills");
        assert_eq!(codex_items.len(), 1);
        assert_eq!(codex_items[0]["id"], "notes");
        assert_eq!(codex_items[0]["path"], "local/notes");
        assert!(codex_items[0].get("files").is_none());

        // Static skill (claude -> pdf) lazily hydrates files from $ZENPIE_SKILLS/pdf.
        let claude = list_index_with(&meta_settings, &json!({"agent": "claude"}), &probe);
        let pdf_item = claude["skills"]
            .as_array()
            .expect("claude skills")
            .iter()
            .find(|s| s["id"] == "pdf")
            .expect("pdf");
        assert_eq!(pdf_item["files"]["SKILL.md"], "# Lazy PDF");
        assert_eq!(pdf_item["files"]["scripts/run.sh"], "echo ok");
        assert!(pdf_item["files"].get(".hidden").is_none());

        // L2 & L3 lazy reads on dynamic skill.
        let l2 = load_skill_with(&meta_settings, "notes", &probe).expect("l2");
        assert_eq!(l2["body"], "# Private Notes");
        assert_eq!(l2["origin"], "local");
        assert_eq!(l2["path"], "local/notes");

        let l3 = load_asset_with(&meta_settings, "notes", "ref.md", &probe).expect("l3");
        assert_eq!(l3, json!(zenpie_plugins_kit::b64_encode(b"details")));
        assert!(load_asset_with(&meta_settings, "notes", "../pdf/SKILL.md", &probe).is_err());
    }

    #[test]
    fn describe_validates_against_decl_1_1_status_and_actions() {
        let cfg = json!({
            "skills": [
                {"id": "pdf", "name": "PDF", "summary": "读写 PDF", "origin": "remote", "path": "pdf"},
                {"id": "notes", "name": "Notes", "summary": "私有笔记", "origin": "local", "path": "local/notes"}
            ]
        });
        let raw = describe(&cfg);
        let ui: zenpie_decl::PluginUiDescribe =
            serde_json::from_value(raw).expect("parse PluginUiDescribe");
        let status = ui.status.as_ref().expect("status");
        zenpie_decl::validate_status_view(status).expect("valid status");
        assert_eq!(
            status.summary.as_deref(),
            Some("已管理 2 项技能 · 远程 1 · 本机 1")
        );
        zenpie_decl::validate_actions(&ui.actions).expect("valid actions");
        assert_eq!(ui.actions.len(), 2);
        assert_eq!(ui.actions[0].id, "paste_skill_import");
        assert_eq!(ui.actions[0].inputs.len(), 1);
        assert_eq!(ui.actions[0].inputs[0].key, "raw");
        assert_eq!(ui.actions[1].id, "import_skill_repo");
        assert_eq!(ui.actions[1].inputs.len(), 2);
        assert_eq!(ui.actions[1].inputs[0].key, "repository");
        assert_eq!(ui.actions[1].inputs[1].key, "skill");
    }
}
