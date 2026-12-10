//! 跨平台路径安全校验、GitHub 仓库地址解析与提交 / 目录树定位。

use serde_json::Value;
use zenpie_plugin::PluginError;
use zenpie_plugins_kit::percent_encode;

use super::cache::{
    CacheStore, CacheSyncParams, DETAIL_TTL_SECS, HttpClient, cache_sync, http_get_with_redirects,
};

fn hidden(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{00ad}'
                | '\u{061c}'
                | '\u{200b}'..='\u{200f}'
                | '\u{202a}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}'
                | '\u{feff}'
        )
}

/// 拒绝可在任一支持平台解释为路径穿越、设备名或 NTFS 数据流的名称。
pub fn portable_part(value: &str) -> bool {
    if value.is_empty()
        || value.len() > 255
        || value.ends_with(['.', ' '])
        || value.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|'])
        || value.chars().any(hidden)
    {
        return false;
    }
    let stem = value
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    !matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) && !["COM", "LPT"].iter().any(|prefix| {
        stem.strip_prefix(prefix).is_some_and(|n| {
            matches!(
                n,
                "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
    })
}

/// 校验多段 POSIX 相对路径。
pub fn portable_path(path: &str) -> bool {
    !path.is_empty() && path.len() <= 1024 && path.split('/').all(portable_part)
}

/// 校验 40 位十六进制 Git 提交 / 树 SHA。
pub fn is_commit_sha(value: &str) -> bool {
    value.len() == 40 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn decode_segment(segment: &str) -> Result<String, PluginError> {
    let mut remaining = segment.as_bytes();
    let mut bytes = Vec::with_capacity(remaining.len());
    while let Some((&first, tail)) = remaining.split_first() {
        if first == b'%' {
            let encoded = tail
                .get(..2)
                .and_then(|n| std::str::from_utf8(n).ok())
                .and_then(|n| u8::from_str_radix(n, 16).ok())
                .ok_or_else(|| PluginError::invalid_input("GitHub 地址的转义无效"))?;
            bytes.push(encoded);
            remaining = &tail[2..];
        } else {
            bytes.push(first);
            remaining = tail;
        }
    }
    let value = String::from_utf8(bytes)
        .map_err(|e| PluginError::invalid_input(format!("GitHub 地址编码无效：{e}")))?;
    if !portable_part(&value) {
        return Err(PluginError::invalid_input("GitHub 地址包含非移植路径"));
    }
    Ok(value)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Repository {
    pub(super) owner: String,
    pub(super) repo: String,
    pub(super) tree: Vec<String>,
}

impl Repository {
    pub(super) fn parse(input: &str) -> Result<Self, PluginError> {
        let input = input.trim();
        if input.len() > 2048 {
            return Err(PluginError::invalid_input("GitHub 地址过长"));
        }
        let (path, is_url) = if let Some(path) = input.strip_prefix("https://github.com/") {
            (path.trim_end_matches('/'), true)
        } else {
            (input, false)
        };
        let parts: Vec<_> = path.split('/').collect();
        let [owner, repo, rest @ ..] = parts.as_slice() else {
            return Err(PluginError::invalid_input(
                "请输入 GitHub owner/repo 或仓库链接",
            ));
        };
        let repo = if is_url {
            repo.strip_suffix(".git").unwrap_or(repo)
        } else {
            repo
        };
        let valid = |s: &str| {
            portable_part(s)
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        };
        if !valid(owner) || !valid(repo) {
            return Err(PluginError::invalid_input("GitHub 仓库地址无效"));
        }
        let tree = match rest {
            [] => vec![],
            ["tree", branch @ ..] if is_url && !branch.is_empty() && branch.len() <= 16 => branch
                .iter()
                .map(|s| decode_segment(s))
                .collect::<Result<_, _>>()?,
            _ => {
                return Err(PluginError::invalid_input(
                    "请输入 GitHub 仓库或其 /tree/ 目录链接",
                ));
            }
        };
        Ok(Self {
            owner: (*owner).to_owned(),
            repo: repo.to_owned(),
            tree,
        })
    }

    pub(super) fn api_url(&self, tail: &[&str], query: Option<&str>) -> String {
        let mut out = format!(
            "https://api.github.com/repos/{}/{}",
            percent_encode(&self.owner),
            percent_encode(&self.repo)
        );
        for seg in tail {
            out.push('/');
            out.push_str(&percent_encode(seg));
        }
        if let Some(q) = query {
            out.push('?');
            out.push_str(q);
        }
        out
    }

    pub(super) fn web_url(&self) -> String {
        format!("https://github.com/{}/{}", self.owner, self.repo)
    }
}

fn extract_commit_and_tree(val: &Value) -> Result<(String, String), PluginError> {
    let sha = val
        .get("sha")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let tree_sha = val
        .get("commit")
        .and_then(|c| c.get("tree"))
        .and_then(|t| t.get("sha"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    if !is_commit_sha(&sha) || !is_commit_sha(&tree_sha) {
        return Err(PluginError::internal("GitHub 未返回完整提交与目录树 SHA"));
    }
    Ok((sha, tree_sha))
}

pub(super) fn resolve_commit(
    store: &impl CacheStore,
    http: &impl HttpClient,
    repo: &Repository,
    now: u64,
) -> Result<(String, String, String), PluginError> {
    const ALLOWED: &[&str] = &["api.github.com"];
    if repo.tree.is_empty() {
        let url = repo.api_url(&["commits"], Some("per_page=1"));
        let res = cache_sync(
            store,
            http,
            &CacheSyncParams {
                url: &url,
                allowed_hosts: ALLOWED,
                ttl: DETAIL_TTL_SECS,
                cache_only: false,
                force: false,
                now,
            },
            |body| {
                let first = body
                    .as_array()
                    .and_then(|a| a.first())
                    .ok_or_else(|| PluginError::internal("仓库尚无提交"))?;
                extract_commit_and_tree(first).map(|_| ())
            },
        )?
        .ok_or_else(|| PluginError::internal("仓库尚无提交"))?;
        let first = res
            .body
            .as_array()
            .and_then(|a| a.first())
            .ok_or_else(|| PluginError::internal("仓库尚无提交"))?;
        let (sha, tree_sha) = extract_commit_and_tree(first)?;
        return Ok((sha, tree_sha, String::new()));
    }

    if is_commit_sha(&repo.tree[0]) {
        let ref_sha = &repo.tree[0];
        let url = repo.api_url(&["commits", ref_sha], None);
        let res = cache_sync(
            store,
            http,
            &CacheSyncParams {
                url: &url,
                allowed_hosts: ALLOWED,
                ttl: DETAIL_TTL_SECS,
                cache_only: false,
                force: false,
                now,
            },
            |body| {
                let (sha, _) = extract_commit_and_tree(body)?;
                if !sha.eq_ignore_ascii_case(ref_sha) {
                    return Err(PluginError::internal("GitHub 返回了其他提交"));
                }
                Ok(())
            },
        )?
        .ok_or_else(|| PluginError::internal("GitHub 未返回提交信息"))?;
        let (sha, tree_sha) = extract_commit_and_tree(&res.body)?;
        return Ok((sha, tree_sha, repo.tree[1..].join("/")));
    }

    let count = repo.tree.len();
    let req_headers = [
        ("accept", "application/json"),
        ("user-agent", "zenpie-skills-hub/1.2.0"),
    ];
    for i in (1..=count).rev() {
        let branch = repo.tree[..i].join("/");
        let url = repo.api_url(&["commits", &branch], None);
        let resp = http_get_with_redirects(http, &url, &req_headers, ALLOWED)?;
        if matches!(resp.status, 404 | 422) {
            continue;
        }
        if !(200..=299).contains(&resp.status) {
            return Err(PluginError::internal(format!(
                "GitHub 查询分支提交失败（HTTP {}）",
                resp.status
            )));
        }
        let body: Value = serde_json::from_slice(&resp.body)
            .map_err(|e| PluginError::internal(format!("GitHub 提交响应解析失败：{e}")))?;
        let (sha, tree_sha) = extract_commit_and_tree(&body)?;
        return Ok((sha, tree_sha, repo.tree[i..].join("/")));
    }
    Err(PluginError::invalid_input(
        "GitHub 找不到该分支、标签或提交",
    ))
}
