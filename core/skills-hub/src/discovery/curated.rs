//! 内置精选 Skills 黄页（编译期打包 `catalogs/skills-curated.json`，空查询与 `source = "curated"` 零网络延迟返回）。

use std::collections::BTreeSet;
use std::sync::OnceLock;

use serde_json::{Value, json};
use zenpie_plugins_kit::str_of;

use super::github::{Repository, portable_part};

/// 编译期内置的精选 Skills 目录 JSON（无需 `raw.githubusercontent.com` 外网权限）。
pub const BUNDLED_CURATED_JSON: &str = include_str!("../../../../catalogs/skills-curated.json");

/// 精选 Skills 支持的分类列表。
pub const CURATED_CATEGORIES: [&str; 5] = ["rust", "frontend", "review", "testing", "writing"];

/// 精选 Skills 主题标签（包含 `"all"` 与各分类展示名）。
pub const CURATED_TOPICS: [(&str, &str); 6] = [
    ("all", "全部"),
    ("rust", "Rust 与系统"),
    ("frontend", "前端与界面"),
    ("review", "代码审查"),
    ("testing", "测试自动化"),
    ("writing", "文档写作"),
];

const TOPIC_KEYWORD_RULES: [(&str, &[&str]); 4] = [
    (
        "rust",
        &["rust", "cargo", "tokio", "ownership", "system", "cpp", "go"],
    ),
    (
        "frontend",
        &[
            "react",
            "next",
            "vue",
            "frontend",
            "css",
            "tailwind",
            "ui",
            "design",
            "web-design",
        ],
    ),
    (
        "testing",
        &[
            "test",
            "tdd",
            "playwright",
            "vitest",
            "jest",
            "qa",
            "verification",
        ],
    ),
    (
        "writing",
        &["doc", "writ", "plan", "readme", "rfc", "spec", "markdown"],
    ),
];

const DEFAULT_SKILL_TOPIC: &str = "review";
const FALLBACK_SUMMARY_TEMPLATE: &str =
    "来自 {repository} 的公开技能（审阅 SKILL.md 通过后可按需同步给各 AI 工具）";

/// 单条通过校验的精选 Skill 记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CuratedSkill {
    pub repository: String,
    pub skill_id: String,
    pub name: String,
    pub category: String,
    pub summary_zh: String,
    pub description: String,
    pub keywords: Vec<String>,
}

impl CuratedSkill {
    /// 判断是否命中分类与小写分词查询。
    pub fn matches(&self, query: &str, category: Option<&str>) -> bool {
        if let Some(cat) = category
            && !self.category.eq_ignore_ascii_case(cat)
        {
            return false;
        }
        if query.is_empty() {
            return true;
        }
        let hay = format!(
            "{} {} {} {} {} {} {}",
            self.name.to_lowercase(),
            self.skill_id.to_lowercase(),
            self.repository.to_lowercase(),
            self.category.to_lowercase(),
            self.summary_zh.to_lowercase(),
            self.description.to_lowercase(),
            self.keywords.join(" ").to_lowercase(),
        );
        query.split_whitespace().all(|tok| hay.contains(tok))
    }

    /// 序列化为与 `skills-search` 兼容且附带分类/主题/中文简介的条目。
    pub fn to_json(&self) -> Value {
        json!({
            "name": self.name,
            "source": self.repository,
            "repository": self.repository,
            "skill_id": self.skill_id,
            "category": self.category,
            "topic": self.category,
            "summary_zh": self.summary_zh,
            "description": self.description,
            "catalog_source": "curated",
            "is_curated": true,
        })
    }
}

/// 校验分类是否合法。
pub fn valid_curated_category(cat: &str) -> bool {
    CURATED_CATEGORIES.contains(&cat)
}

/// 解析并校验 `catalogs/skills-curated.json`。
pub fn parse_curated_skills(body: &Value) -> Result<Vec<CuratedSkill>, String> {
    let version = body
        .get("schema_version")
        .and_then(Value::as_u64)
        .unwrap_or(1);
    if version != 1 {
        return Err(format!("不支持的精选 Skills 黄页版本 {version}"));
    }
    let arr = body
        .get("skills")
        .and_then(Value::as_array)
        .ok_or_else(|| "精选 Skills 黄页缺少 skills 数组".to_string())?;

    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for raw in arr.iter().take(256) {
        let repository = str_of(raw, "repository").trim().to_string();
        let skill_id = str_of(raw, "skill_id").trim().to_string();
        let name = str_of(raw, "name").trim().to_string();
        let category = str_of(raw, "category").trim().to_ascii_lowercase();
        let summary_zh = str_of(raw, "summary_zh").trim().to_string();
        let description = str_of(raw, "description").trim().to_string();
        if Repository::parse(&repository).is_err()
            || !portable_part(&skill_id)
            || name.is_empty()
            || name.len() > 256
            || !valid_curated_category(&category)
            || summary_zh.is_empty()
            || description.is_empty()
        {
            continue;
        }
        let dedup_key = (
            repository.to_ascii_lowercase(),
            skill_id.to_ascii_lowercase(),
        );
        if !seen.insert(dedup_key) {
            continue;
        }
        let keywords = raw
            .get("keywords")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .take(24)
                    .filter_map(Value::as_str)
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        out.push(CuratedSkill {
            repository,
            skill_id,
            name,
            category,
            summary_zh,
            description,
            keywords,
        });
    }
    if out.is_empty() {
        return Err("精选 Skills 黄页为空或全部条目未通过校验".into());
    }
    Ok(out)
}

/// 规范目录来源展示名称。
pub fn source_label_for(source_id: &str) -> &'static str {
    match source_id.trim().to_ascii_lowercase().as_str() {
        "curated" => "官方精选",
        "skills_sh" | "skills.sh" => "skills.sh",
        "github" => "GitHub",
        _ => "技能目录",
    }
}

/// 编译期内置精选 Skills 缓存切片（仅解析一次）。
pub fn bundled_curated_slice() -> &'static [CuratedSkill] {
    static BUNDLED: OnceLock<Vec<CuratedSkill>> = OnceLock::new();
    BUNDLED.get_or_init(|| {
        serde_json::from_str::<Value>(BUNDLED_CURATED_JSON)
            .ok()
            .and_then(|v| parse_curated_skills(&v).ok())
            .unwrap_or_default()
    })
}

/// 按关键词与可选分类检索精选 Skills。
pub fn search_curated(entries: &[CuratedSkill], query: &str, category: Option<&str>) -> Vec<Value> {
    let normalized_query = query
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    let normalized_cat = category
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty() && s != "all");
    entries
        .iter()
        .filter(|s| s.matches(&normalized_query, normalized_cat.as_deref()))
        .map(CuratedSkill::to_json)
        .collect()
}

/// 导出主题列表 JSON（供 `skills-capabilities` 与 `skills-curated-meta` 共用）。
pub fn curated_topics_json() -> Value {
    Value::Array(
        CURATED_TOPICS
            .iter()
            .map(|(code, label)| json!({"code": code, "label": label}))
            .collect(),
    )
}

fn matches_keyword_boundary(hay: &str, tokens: &[&str], kw: &str) -> bool {
    if kw.is_empty() {
        return false;
    }
    if kw.contains('-') || kw.contains(' ') {
        let mut rest = hay;
        while let Some(pos) = rest.find(kw) {
            let before_ok = rest[..pos]
                .chars()
                .next_back()
                .is_none_or(|c| !c.is_ascii_alphanumeric());
            let after_ok = rest[pos + kw.len()..]
                .chars()
                .next()
                .is_none_or(|c| !c.is_ascii_alphanumeric());
            if before_ok && after_ok {
                return true;
            }
            rest = &rest[pos + kw.len()..];
        }
        return false;
    }
    if matches!(kw, "doc" | "writ" | "plan" | "test" | "next") {
        return tokens.iter().any(|t| t.starts_with(kw));
    }
    tokens.contains(&kw)
}

pub fn infer_skill_topic(repo: &str, skill_id: &str, name: &str) -> &'static str {
    let hay = format!(
        "{} {} {}",
        repo.to_ascii_lowercase(),
        skill_id.to_ascii_lowercase(),
        name.to_ascii_lowercase()
    );
    let tokens: Vec<&str> = hay
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect();
    for (topic, kws) in TOPIC_KEYWORD_RULES {
        if kws
            .iter()
            .any(|k| matches_keyword_boundary(&hay, &tokens, k))
        {
            return topic;
        }
    }
    DEFAULT_SKILL_TOPIC
}

/// 为任意搜索命中项补全规范 `topic`、`summary_zh` 与 `is_curated`。
pub fn enrich_skill_metadata(
    curated: &[CuratedSkill],
    repository: &str,
    skill_id: &str,
    name: &str,
    explicit_topic: Option<&str>,
    explicit_summary: Option<&str>,
) -> (&'static str, String, bool) {
    let repo_trim = repository.trim();
    let id_trim = skill_id.trim();
    let known = curated.iter().find(|k| {
        k.repository.eq_ignore_ascii_case(repo_trim) && k.skill_id.eq_ignore_ascii_case(id_trim)
    });
    let explicit_canon = explicit_topic
        .map(|s| s.trim().to_ascii_lowercase())
        .and_then(|s| CURATED_CATEGORIES.iter().copied().find(|c| *c == s));
    let topic = explicit_canon
        .or_else(|| {
            known.and_then(|k| {
                CURATED_CATEGORIES
                    .iter()
                    .copied()
                    .find(|c| *c == k.category)
            })
        })
        .unwrap_or_else(|| infer_skill_topic(repo_trim, id_trim, name));
    let summary_zh = explicit_summary
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| known.map(|k| k.summary_zh.clone()))
        .unwrap_or_else(|| FALLBACK_SUMMARY_TEMPLATE.replace("{repository}", repo_trim));
    (topic, summary_zh, known.is_some())
}

/// `ui-decl#invoke-action("skills-curated-meta")` 实现：从 `catalogs/skills-curated.json` 导出
/// 主题定义、分类推断规则、来源文案与精选条目中文简介；若请求附带 `hits`，同步返回富化后的 `enriched_hits`。
pub fn curated_meta_action(call: &Value) -> Value {
    let curated = bundled_curated_slice();
    let entries: Vec<Value> = curated
        .iter()
        .map(|s| {
            json!({
                "repository": s.repository,
                "skill_id": s.skill_id,
                "name": s.name,
                "topic": s.category,
                "category": s.category,
                "summary_zh": s.summary_zh,
                "description": s.description,
                "keywords": s.keywords,
            })
        })
        .collect();

    let topic_rules = json!({
        "default_topic": DEFAULT_SKILL_TOPIC,
        "rules": TOPIC_KEYWORD_RULES
            .iter()
            .map(|(topic, kws)| json!({"topic": topic, "keywords": kws}))
            .collect::<Vec<_>>(),
    });

    let mut out = json!({
        "schema_version": 1,
        "source_id": "skills_sh",
        "source_label": source_label_for("skills_sh"),
        "search_placeholder": "搜索技能关键词，如 rust、playwright、code review",
        "directory_subtitle": "从官方精选与 skills.sh 公开目录浏览并安全审阅技能",
        "sources": [
            {"id": "curated", "label": source_label_for("curated")},
            {"id": "skills_sh", "label": source_label_for("skills_sh")},
            {"id": "github", "label": source_label_for("github")},
        ],
        "topics": curated_topics_json(),
        "topic_rules": topic_rules,
        "fallback_summary_template": FALLBACK_SUMMARY_TEMPLATE,
        "entries": entries,
    });

    if let Some(hits) = call.get("hits").and_then(Value::as_array) {
        let enriched: Vec<Value> = hits
            .iter()
            .map(|item| {
                let repo = str_of(item, "repository");
                let repo = if repo.trim().is_empty() {
                    str_of(item, "source")
                } else {
                    repo
                };
                let skill_id = str_of(item, "skill_id");
                let name = str_of(item, "name");
                let explicit_topic = item
                    .get("topic")
                    .or_else(|| item.get("category"))
                    .and_then(Value::as_str);
                let explicit_summary = item.get("summary_zh").and_then(Value::as_str);
                let (topic, summary_zh, is_curated) = enrich_skill_metadata(
                    curated,
                    repo,
                    skill_id,
                    name,
                    explicit_topic,
                    explicit_summary,
                );
                json!({
                    "repository": repo.trim(),
                    "skill_id": skill_id.trim(),
                    "name": name.trim(),
                    "topic": topic,
                    "category": topic,
                    "summary_zh": summary_zh,
                    "is_curated": is_curated,
                })
            })
            .collect();
        out["enriched_hits"] = Value::Array(enriched);
    }

    out
}
