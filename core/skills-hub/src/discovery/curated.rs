//! 内置精选 Skills 黄页（编译期打包 `catalogs/skills-curated.json`，空查询与 `source = "curated"` 零网络延迟返回）。

use std::collections::BTreeSet;

use serde_json::{Value, json};
use zenpie_plugins_kit::str_of;

use super::github::{Repository, portable_part};

/// 编译期内置的精选 Skills 目录 JSON（无需 `raw.githubusercontent.com` 外网权限）。
pub const BUNDLED_CURATED_JSON: &str = include_str!("../../../../catalogs/skills-curated.json");

/// 精选 Skills 支持的分类列表。
pub const CURATED_CATEGORIES: [&str; 5] = ["rust", "frontend", "review", "testing", "writing"];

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

    /// 序列化为与 `skills-search` 兼容且附带分类/中文简介的条目。
    pub fn to_json(&self) -> Value {
        json!({
            "name": self.name,
            "source": self.repository,
            "repository": self.repository,
            "skill_id": self.skill_id,
            "category": self.category,
            "summary_zh": self.summary_zh,
            "description": self.description,
            "catalog_source": "curated",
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

/// 加载编译期内置精选 Skills 列表。
pub fn bundled_curated_skills() -> Vec<CuratedSkill> {
    serde_json::from_str::<Value>(BUNDLED_CURATED_JSON)
        .ok()
        .and_then(|v| parse_curated_skills(&v).ok())
        .unwrap_or_default()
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
