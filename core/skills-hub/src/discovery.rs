//! Skills 黄页搜索（`skills.sh`）与 GitHub 仓库固定提交发现。
//!
//! 缓存全部保存在插件隔离存储（`DirStorage`）中，由宿主注入 `now_unix_secs` 驱动 Fresh TTL、
//! ETag 条件请求、限流冷却（`retry_at`）与 LRU 淘汰（最多 64 条），严禁在 `wasm32` 上调用系统时钟。
//! 原始文件正文（`raw.githubusercontent.com`）不经过本插件，交由宿主 `zenpie-agent` 直接按固定提交拉取并审阅。

mod cache;
mod curated;
mod github;
mod import;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;

use serde_json::{Value, json};
use zenpie_plugin::PluginError;
use zenpie_plugins_kit::{action_call, percent_encode};

use cache::{CacheSyncParams, cache_sync};
use curated::{
    CURATED_CATEGORIES, bundled_curated_slice, curated_meta_action, curated_topics_json,
    enrich_skill_metadata, search_curated, source_label_for,
};
use github::{Repository, resolve_commit};

pub use cache::{
    CacheStore, DETAIL_TTL_SECS, HttpClient, HttpResponse, MAX_CACHE_ENTRIES, SEARCH_TTL_SECS,
};
pub use curated::{CuratedSkill, parse_curated_skills, valid_curated_category};
pub use github::{is_commit_sha, portable_part, portable_path};
pub use import::parse_skill_import;

fn skills_search_url(query: &str) -> Result<Option<String>, PluginError> {
    let normalized = query
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    if normalized.len() > 256 {
        return Err(PluginError::invalid_input("搜索词过长"));
    }
    if normalized.chars().count() < 2 {
        return Ok(None);
    }
    Ok(Some(format!(
        "https://skills.sh/api/search?q={}&limit=24",
        percent_encode(&normalized)
    )))
}

fn parse_skills_sh_items(body: &Value) -> Result<Vec<Value>, PluginError> {
    let arr = body
        .get("skills")
        .and_then(Value::as_array)
        .ok_or_else(|| PluginError::internal("skills.sh 响应缺少 skills 数组"))?;
    let curated = bundled_curated_slice();
    let mut items = Vec::new();
    for raw in arr {
        let Some(name) = raw.get("name").and_then(Value::as_str) else {
            continue;
        };
        let Some(source) = raw.get("source").and_then(Value::as_str) else {
            continue;
        };
        let Some(skill_id) = raw
            .get("skillId")
            .or_else(|| raw.get("skill_id"))
            .and_then(Value::as_str)
        else {
            continue;
        };
        if Repository::parse(source).is_ok() && portable_part(skill_id) && name.len() <= 256 {
            let (topic, summary_zh, is_curated) =
                enrich_skill_metadata(curated, source, skill_id, name, None, None);
            items.push(json!({
                "name": name,
                "source": source,
                "skill_id": skill_id,
                "topic": topic,
                "category": topic,
                "summary_zh": summary_zh,
                "is_curated": is_curated,
            }));
        }
    }
    Ok(items)
}

fn skills_search(
    args: &Value,
    http: &impl HttpClient,
    store: &impl CacheStore,
) -> Result<Value, PluginError> {
    let source = args
        .get("source")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("skills_sh");
    if !matches!(source, "curated" | "skills_sh") {
        return Err(PluginError::invalid_input(format!(
            "不支持的 Skills 搜索源 `{source}`"
        )));
    }
    let query = args
        .get("query")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let category = args.get("category").and_then(Value::as_str);
    let cache_only = args
        .get("cache_only")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let force = args.get("force").and_then(Value::as_bool).unwrap_or(false);
    let now = args
        .get("now_unix_secs")
        .and_then(Value::as_u64)
        .unwrap_or(0);

    // 显式指定 `curated`，或默认搜索词为空时直接返回内置精选推荐，避免空白屏。
    if source == "curated" || query.trim().is_empty() {
        let curated = bundled_curated_slice();
        let items = search_curated(curated, query, category);
        return Ok(json!({
            "items": items,
            "source": "curated",
            "source_id": "curated",
            "source_label": source_label_for("curated"),
            "categories": CURATED_CATEGORIES,
            "fetched_at": (now > 0).then_some(now),
            "stale": false,
            "offline": false,
        }));
    }

    let Some(url) = skills_search_url(query)? else {
        return Ok(Value::Null);
    };
    let Some(res) = cache_sync(
        store,
        http,
        &CacheSyncParams {
            url: &url,
            allowed_hosts: &["skills.sh"],
            ttl: SEARCH_TTL_SECS,
            cache_only,
            force,
            now,
        },
        |body| {
            body.get("skills")
                .and_then(Value::as_array)
                .ok_or_else(|| PluginError::internal("skills.sh 响应缺少 skills 数组"))
                .map(|_| ())
        },
    )?
    else {
        return Ok(Value::Null);
    };
    let items = parse_skills_sh_items(&res.body)?;
    Ok(json!({
        "items": items,
        "source_id": "skills_sh",
        "source_label": source_label_for("skills_sh"),
        "fetched_at": res.fetched_at,
        "stale": res.stale,
        "offline": res.offline,
    }))
}

fn extract_frontmatter_name(skill_md: &str) -> Option<String> {
    let mut lines = skill_md.trim_start_matches('\u{feff}').lines();
    if lines.next()?.trim() != "---" {
        return None;
    }
    for line in lines {
        let trimmed = line.trim();
        if trimmed == "---" || trimmed == "..." {
            break;
        }
        if line.starts_with([' ', '\t', '-']) {
            continue;
        }
        if let Some((key, after)) = line.split_once(':')
            && key.trim() == "name"
        {
            let raw = after.trim();
            let val = if (raw.starts_with('"') && raw.ends_with('"') && raw.len() >= 2)
                || (raw.starts_with('\'') && raw.ends_with('\'') && raw.len() >= 2)
            {
                &raw[1..raw.len() - 1]
            } else {
                raw.split('#').next().unwrap_or(raw).trim()
            };
            if !val.is_empty() {
                return Some(val.to_string());
            }
        }
    }
    None
}

fn probe_skill_frontmatter_name(
    store: &impl CacheStore,
    http: &impl HttpClient,
    repo: &Repository,
    blob_sha: &str,
    now: u64,
) -> Option<String> {
    if !is_commit_sha(blob_sha) {
        return None;
    }
    let url = repo.api_url(&["git", "blobs", blob_sha], None);
    let res = cache_sync(
        store,
        http,
        &CacheSyncParams {
            url: &url,
            allowed_hosts: &["api.github.com"],
            ttl: DETAIL_TTL_SECS,
            cache_only: false,
            force: false,
            now,
        },
        |body| {
            if body.get("content").and_then(Value::as_str).is_none() {
                return Err(PluginError::internal("GitHub blob 缺少 content"));
            }
            Ok(())
        },
    )
    .ok()??;
    let b64: String = res
        .body
        .get("content")
        .and_then(Value::as_str)?
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    let raw = zenpie_plugins_kit::b64_decode(&b64)?;
    let text = String::from_utf8(raw).ok()?;
    extract_frontmatter_name(&text)
}

fn skills_discover(
    args: &Value,
    http: &impl HttpClient,
    store: &impl CacheStore,
) -> Result<Value, PluginError> {
    let input = args
        .get("repository")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let skill = args
        .get("skill")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let extra_subpath = args
        .get("subpath")
        .or_else(|| args.get("path"))
        .and_then(Value::as_str)
        .map(|s| s.trim().trim_matches('/'))
        .filter(|s| !s.is_empty());
    if let Some(sp) = extra_subpath
        && !portable_path(sp)
    {
        return Err(PluginError::invalid_input("技能子目录路径不合法"));
    }
    let now = args
        .get("now_unix_secs")
        .and_then(Value::as_u64)
        .unwrap_or(0);

    let repo = Repository::parse(input)?;
    let (commit_sha, tree_sha, resolved_subpath) = resolve_commit(store, http, &repo, now)?;
    let subpath = match (resolved_subpath.is_empty(), extra_subpath) {
        (true, Some(sp)) => sp.to_string(),
        (false, Some(sp)) => format!("{resolved_subpath}/{sp}"),
        (_, None) => resolved_subpath,
    };
    let tree_url = repo.api_url(&["git", "trees", &tree_sha], Some("recursive=1"));
    let tree_res = cache_sync(
        store,
        http,
        &CacheSyncParams {
            url: &tree_url,
            allowed_hosts: &["api.github.com"],
            ttl: DETAIL_TTL_SECS,
            cache_only: false,
            force: false,
            now,
        },
        |body| {
            if body
                .get("truncated")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                return Err(PluginError::internal("GitHub 返回的目录树被截断"));
            }
            if !body.get("tree").is_some_and(Value::is_array) {
                return Err(PluginError::internal("GitHub 目录树缺少 tree 数组"));
            }
            Ok(())
        },
    )?
    .ok_or_else(|| PluginError::internal("GitHub 未返回目录树"))?;

    let raw_entries = tree_res
        .body
        .get("tree")
        .and_then(Value::as_array)
        .ok_or_else(|| PluginError::internal("GitHub 目录树格式无效"))?;

    let mut candidate_paths: Vec<String> = raw_entries
        .iter()
        .filter_map(|entry| {
            let kind = entry.get("type")?.as_str()?;
            let mode = entry.get("mode")?.as_str()?;
            let path = entry.get("path")?.as_str()?;
            if kind != "blob" || !matches!(mode, "100644" | "100755") || !portable_path(path) {
                return None;
            }
            let (parent, basename) = path.rsplit_once('/').unwrap_or(("", path));
            (basename == "SKILL.md"
                && (subpath.is_empty()
                    || parent == subpath
                    || parent
                        .strip_prefix(&subpath)
                        .is_some_and(|p| p.starts_with('/'))))
            .then(|| parent.to_owned())
        })
        .collect();
    candidate_paths.sort_unstable();
    candidate_paths.dedup();

    if let Some(name) = skill {
        let mut matches: Vec<String> = candidate_paths
            .iter()
            .filter(|path| {
                if path.is_empty() {
                    repo.repo.eq_ignore_ascii_case(name)
                } else {
                    path.rsplit('/')
                        .next()
                        .is_some_and(|seg| seg.eq_ignore_ascii_case(name))
                }
            })
            .cloned()
            .collect();
        if matches.is_empty() {
            for cand in candidate_paths.iter().take(8) {
                let target_path = if cand.is_empty() {
                    "SKILL.md".to_string()
                } else {
                    format!("{cand}/SKILL.md")
                };
                let blob_sha = raw_entries
                    .iter()
                    .find(|e| e.get("path").and_then(Value::as_str) == Some(target_path.as_str()))
                    .and_then(|e| e.get("sha").and_then(Value::as_str));
                if let Some(sha) = blob_sha
                    && let Some(fm_name) =
                        probe_skill_frontmatter_name(store, http, &repo, sha, now)
                    && fm_name.eq_ignore_ascii_case(name)
                {
                    matches.push(cand.clone());
                }
            }
        }
        if matches.is_empty() {
            return Err(PluginError::invalid_input(format!(
                "仓库中未找到名为 `{name}` 的技能"
            )));
        }
        candidate_paths = matches;
    }

    if candidate_paths.is_empty() {
        return Err(PluginError::invalid_input(
            "该路径下未找到普通文件 SKILL.md",
        ));
    }

    let mut blobs_by_cand: BTreeMap<String, Vec<Value>> = candidate_paths
        .iter()
        .map(|c| (c.clone(), Vec::new()))
        .collect();
    let has_root_cand = blobs_by_cand.contains_key("");

    for entry in raw_entries {
        let Some(path) = entry.get("path").and_then(Value::as_str) else {
            continue;
        };
        let kind = entry
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if kind == "tree" {
            continue;
        }
        let mode = entry
            .get("mode")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let size = entry.get("size").and_then(Value::as_u64);

        if has_root_cand && let Some(list) = blobs_by_cand.get_mut("") {
            list.push(json!({
                "path": path,
                "size": size,
                "executable": mode == "100755",
                "mode": mode,
                "kind": kind,
            }));
        }
        let mut cur = path;
        while let Some((parent, _)) = cur.rsplit_once('/') {
            if let Some(list) = blobs_by_cand.get_mut(parent)
                && let Some(rel) = path.strip_prefix(parent).and_then(|r| r.strip_prefix('/'))
            {
                list.push(json!({
                    "path": rel,
                    "size": size,
                    "executable": mode == "100755",
                    "mode": mode,
                    "kind": kind,
                }));
            }
            cur = parent;
        }
    }

    let candidates: Vec<Value> = candidate_paths
        .into_iter()
        .map(|cand| {
            let blobs = blobs_by_cand.remove(&cand).unwrap_or_default();
            json!({
                "subpath": cand,
                "blobs": blobs,
            })
        })
        .collect();

    let source_id = args
        .get("source")
        .or_else(|| args.get("source_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(if skill.is_some() {
            "skills_sh"
        } else {
            "github"
        });

    Ok(json!({
        "owner": repo.owner,
        "repo": repo.repo,
        "repository_url": repo.web_url(),
        "commit_sha": commit_sha,
        "source_id": source_id,
        "source_label": source_label_for(source_id),
        "candidates": candidates,
    }))
}

/// 统一分发 `ui-decl::invoke-action`（纯函数入口，便于原生单测与 Wasm 共用）。
pub fn invoke_action_with(
    args: &Value,
    http: &impl HttpClient,
    store: &impl CacheStore,
) -> Result<Value, PluginError> {
    let (call, action) = action_call(args);
    match action {
        "skills-capabilities" => Ok(json!({
            "skills_search": true,
            "sources": ["curated", "skills_sh", "github"],
            "categories": CURATED_CATEGORIES,
            "topics": curated_topics_json(),
        })),
        "skills-curated-meta" => Ok(curated_meta_action(call)),
        "skills-search" => skills_search(call, http, store),
        "skills-discover" => skills_discover(call, http, store),
        "parse_skill_import" => {
            let input = call
                .get("input")
                .or_else(|| call.get("inputs"))
                .unwrap_or(call);
            let raw = input.get("raw").and_then(Value::as_str).unwrap_or_default();
            parse_skill_import(raw)
        }
        _ => Err(PluginError::unsupported(format!(
            "skills-hub 不支持界面动作 `{action}`"
        ))),
    }
}

#[cfg(target_arch = "wasm32")]
struct WasmHttpClient;

#[cfg(target_arch = "wasm32")]
impl HttpClient for WasmHttpClient {
    fn get(
        &self,
        url: &str,
        headers: &[(&str, &str)],
        timeout_ms: u32,
    ) -> Result<HttpResponse, PluginError> {
        let wit_headers: Vec<Value> = headers
            .iter()
            .map(|(k, v)| zenpie_plugins_kit::header(k, v))
            .collect();
        let (status, raw_headers, body) =
            zenpie_plugins_kit::wasm::http("GET", url, wit_headers, None, timeout_ms)?;
        let decoded_headers = raw_headers
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|h| {
                let name = h.get("name")?.as_str()?.to_ascii_lowercase();
                let raw = zenpie_plugins_kit::b64_decode(h.get("value")?.as_str()?)?;
                let val = String::from_utf8(raw).ok()?;
                Some((name, val))
            })
            .collect();
        Ok(HttpResponse {
            status,
            headers: decoded_headers,
            body,
        })
    }
}

#[cfg(target_arch = "wasm32")]
struct WasmCacheStore;

#[cfg(target_arch = "wasm32")]
impl CacheStore for WasmCacheStore {
    fn read(&self, key: &str) -> Result<Option<Vec<u8>>, PluginError> {
        zenpie_plugin::guest::host::storage_read(key)
    }

    fn write(&self, key: &str, data: &[u8]) -> Result<(), PluginError> {
        zenpie_plugin::guest::host::storage_write(key, data)
    }

    fn delete(&self, key: &str) -> Result<(), PluginError> {
        zenpie_plugin::guest::host::storage_delete(key)
    }
}

/// Wasm 侧 `ui-decl::invoke-action` 入口。
#[cfg(target_arch = "wasm32")]
pub fn invoke_action_wasm(args: &Value) -> Result<Value, PluginError> {
    invoke_action_with(args, &WasmHttpClient, &WasmCacheStore)
}

#[cfg(not(target_arch = "wasm32"))]
struct NoopHttp;

#[cfg(not(target_arch = "wasm32"))]
impl HttpClient for NoopHttp {
    fn get(
        &self,
        _url: &str,
        _headers: &[(&str, &str)],
        _timeout_ms: u32,
    ) -> Result<HttpResponse, PluginError> {
        Err(PluginError::unsupported("原生目标不支持宿主 HTTP 探测"))
    }
}

#[cfg(not(target_arch = "wasm32"))]
struct NoopStore;

#[cfg(not(target_arch = "wasm32"))]
impl CacheStore for NoopStore {
    fn read(&self, _key: &str) -> Result<Option<Vec<u8>>, PluginError> {
        Ok(None)
    }
    fn write(&self, _key: &str, _data: &[u8]) -> Result<(), PluginError> {
        Ok(())
    }
    fn delete(&self, _key: &str) -> Result<(), PluginError> {
        Ok(())
    }
}

/// 非 wasm32 占位入口（用于 rlib 编译与纯能力查询）。
#[cfg(not(target_arch = "wasm32"))]
pub fn invoke_action_wasm(args: &Value) -> Result<Value, PluginError> {
    invoke_action_with(args, &NoopHttp, &NoopStore)
}
