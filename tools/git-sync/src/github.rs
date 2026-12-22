use std::cell::Cell;
use std::collections::BTreeMap;

use serde_json::{Value, json};
use zenpie_plugin::PluginError;
use zenpie_plugins_kit::net::{LruCache, Store};
use zenpie_plugins_kit::{
    b64_decode, b64_encode, header, header_value, parse_http_date_secs, percent_encode,
    retry_after_ms,
};

use crate::{
    DEFAULT_GITIGNORE, GITHUB_API_BASE, GitHubTarget, git_blob_sha1, is_excluded_sync_path,
};

const API_VERSION: &str = "2022-11-28";
const USER_AGENT: &str = "ZenPie-Git-Sync/0.0.7";
const DEFAULT_TIMEOUT_MS: u32 = 15_000;
const MAX_BLOB_BYTES: usize = 4 * 1024 * 1024;
const MAX_CACHE_BLOB_BYTES: usize = 512 * 1024;
const MAX_TREE_FILES: usize = 512;
const INLINE_BLOB_MAX_BYTES: usize = 512 * 1024;
const INLINE_TREE_TOTAL_BUDGET: usize = 2 * 1024 * 1024;
const GRAPHQL_BLOB_BATCH_SIZE: usize = 40;
const MAX_REST_BLOB_FETCHES: usize = 64;
const TREE_CACHE: LruCache = LruCache::new("mem.sync.tree.idx", "mem.sync.tree.c.", 32);
const BLOB_CACHE: LruCache = LruCache::new("mem.sync.blob.idx", "mem.sync.blob.c.", 768);

thread_local! {
    static CACHE_TICK: Cell<u64> = const { Cell::new(0) };
}

fn next_cache_ts(io: &dyn GitHubIo) -> u64 {
    let now = io.now_unix_secs();
    CACHE_TICK.with(|cell| {
        let next = cell.get().saturating_add(1).max(now).max(1);
        cell.set(next);
        next
    })
}

pub trait GitHubIo {
    fn http_json(
        &self,
        method: &str,
        url: &str,
        headers: Vec<Value>,
        body: Option<&Value>,
        timeout_ms: u32,
    ) -> Result<(u16, Value, Value), PluginError>;

    fn storage_read(&self, key: &str) -> Option<Vec<u8>>;

    fn storage_write(&self, key: &str, data: &[u8]) -> Result<(), PluginError>;

    fn storage_delete(&self, _key: &str) {}

    fn now_unix_secs(&self) -> u64 {
        0
    }
}

struct IoStore<'a>(&'a dyn GitHubIo);

impl Store for IoStore<'_> {
    fn read(&self, key: &str) -> Option<Vec<u8>> {
        self.0.storage_read(key)
    }

    fn write(&self, key: &str, data: &[u8]) {
        let _ = self.0.storage_write(key, data);
    }

    fn delete(&self, key: &str) {
        self.0.storage_delete(key);
    }
}

/// 仓库连接与权限检查结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoCheckResult {
    /// 仓库归属者。
    pub owner: String,
    /// 仓库名。
    pub repo: String,
    /// 目标同步分支。
    pub branch: String,
    /// 仓库默认分支。
    pub default_branch: String,
    /// 是否为私有仓库（校验通过时恒为 `true`）。
    pub is_private: bool,
    /// 当前 Token 是否具备推送权限（Fine-grained PAT 可能不返回 `permissions` 字段，默认视为允许并由写操作最终核验）。
    pub can_push: bool,
    /// 目标分支当前最新 commit SHA（空仓或分支未建立时为 `None`）。
    pub head_commit: Option<String>,
}

/// 读取远端树结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeReadResult {
    /// 是否命中了可用数据（`cache_only = true` 且本地无缓存时为 `false`）。
    pub cached: bool,
    /// 相对路径 -> 文件原始字节。
    pub files: BTreeMap<String, Vec<u8>>,
}

/// 提交并推送参数。
#[derive(Debug, Clone)]
pub struct CommitPushParams<'a> {
    /// 目标仓库与分支。
    pub target: &'a GitHubTarget,
    /// GitHub PAT。
    pub token: &'a str,
    /// 本次提交期望基于的父 commit SHA（空仓或新建分支时为 `None`）。
    pub base_commit: Option<&'a str>,
    /// 本次期望写入的完整受管文件快照（相对路径 -> 原始字节）。
    pub files: &'a BTreeMap<String, Vec<u8>>,
    /// 提交说明。
    pub message: &'a str,
}

/// 提交并推送结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitPushResult {
    /// 推送成功后的新 commit SHA；遇到并发非快进碰撞时为 `None`。
    pub commit: Option<String>,
    /// 远端分支已被并发更新（非快进冲突），宿主应重新拉取并合并重试。
    pub non_fast_forward: bool,
    /// 本次实际上传的 Blob 数量。
    pub uploaded_blobs: usize,
    /// 本次直接复用远端 Blob SHA 的文件数量。
    pub reused_blobs: usize,
}

fn github_headers(token: &str) -> Result<Vec<Value>, PluginError> {
    let clean = token.trim();
    if clean.is_empty() {
        return Err(PluginError::new(
            "unauthorized",
            "尚未配置 GitHub 上传 Token（PAT），请在同步设置中填写后重试",
        ));
    }
    if !clean.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(PluginError::invalid_input(
            "GitHub Token 格式无效（不能包含空格或换行）",
        ));
    }
    Ok(vec![
        header("authorization", &format!("Bearer {clean}")),
        header("accept", "application/vnd.github+json"),
        header("x-github-api-version", API_VERSION),
        header("user-agent", USER_AGENT),
    ])
}

fn encode_branch_ref(branch: &str) -> String {
    branch
        .split('/')
        .map(percent_encode)
        .collect::<Vec<_>>()
        .join("/")
}

fn repo_url(target: &GitHubTarget, suffix: &str) -> String {
    format!(
        "{GITHUB_API_BASE}/repos/{}/{}{suffix}",
        percent_encode(&target.owner),
        percent_encode(&target.repo),
    )
}

fn api_message(body: &Value) -> String {
    body.get("message")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("未知错误")
        .to_string()
}

fn compute_rate_limit_retry_ms(headers: &Value) -> u64 {
    if let Some(ms) = retry_after_ms(headers) {
        return ms.clamp(1_000, 3_600_000);
    }
    if let Some(reset_secs) =
        header_value(headers, "x-ratelimit-reset").and_then(|s| s.trim().parse::<i64>().ok())
        && let Some(date_secs) =
            header_value(headers, "date").and_then(|s| parse_http_date_secs(&s))
    {
        let diff = (reset_secs - date_secs).max(1) as u64;
        return diff.saturating_mul(1_000).clamp(1_000, 3_600_000);
    }
    60_000
}

fn is_github_rate_limited(status: u16, headers: &Value, msg: &str) -> bool {
    if status == 429 {
        return true;
    }
    if status != 403 {
        return false;
    }
    if header_value(headers, "x-ratelimit-remaining").as_deref() == Some("0")
        || retry_after_ms(headers).is_some()
    {
        return true;
    }
    let lower = msg.to_ascii_lowercase();
    lower.contains("rate limit") || lower.contains("abuse")
}

fn map_github_error(status: u16, headers: &Value, body: &Value, context: &str) -> PluginError {
    let msg = api_message(body);
    if is_github_rate_limited(status, headers, &msg) {
        let retry_ms = compute_rate_limit_retry_ms(headers);
        return PluginError::quota_exhausted(
            format!("GitHub API 触发速率限制（{context}：{msg}）"),
            Some(retry_ms),
        );
    }
    match status {
        401 => PluginError::new(
            "unauthorized",
            format!("GitHub Token 无效或已过期（{context}：{msg}）"),
        ),
        403 => PluginError::new(
            "unauthorized",
            format!("GitHub Token 权限不足（{context}：{msg}）"),
        ),
        404 => PluginError::invalid_input(format!(
            "未找到目标 GitHub 仓库或资源，请确认用户名、仓库名正确且 Token 拥有该私有仓库的 Contents 读写权限（{context}：{msg}）"
        )),
        _ => PluginError::internal(format!("GitHub API 返回 HTTP {status}（{context}：{msg}）")),
    }
}

fn is_valid_git_sha(sha: &str) -> bool {
    sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit())
}

fn load_cached_tree_index(io: &dyn GitHubIo, commit_sha: &str) -> Option<BTreeMap<String, String>> {
    let clean = commit_sha.trim().to_ascii_lowercase();
    if !is_valid_git_sha(&clean) {
        return None;
    }
    let store = IoStore(io);
    let ts = next_cache_ts(io);
    let raw = TREE_CACHE.get_bytes(&store, &clean, ts)?;
    let val: Value = serde_json::from_slice(&raw).ok()?;
    let obj = val.as_object()?;
    let mut map = BTreeMap::new();
    for (path, sha_val) in obj {
        if let Some(sha) = sha_val.as_str() {
            map.insert(path.clone(), sha.to_string());
        }
    }
    Some(map)
}

fn save_cached_tree_index(io: &dyn GitHubIo, commit_sha: &str, index: &BTreeMap<String, String>) {
    let clean = commit_sha.trim().to_ascii_lowercase();
    if is_valid_git_sha(&clean)
        && let Ok(bytes) = serde_json::to_vec(index)
    {
        let store = IoStore(io);
        let ts = next_cache_ts(io);
        TREE_CACHE.put_bytes(&store, &clean, &bytes, ts);
    }
}

fn load_cached_blob(io: &dyn GitHubIo, blob_sha: &str) -> Option<Vec<u8>> {
    let clean = blob_sha.trim().to_ascii_lowercase();
    if !is_valid_git_sha(&clean) {
        return None;
    }
    let store = IoStore(io);
    let ts = next_cache_ts(io);
    BLOB_CACHE.get_bytes(&store, &clean, ts)
}

fn save_cached_blob(io: &dyn GitHubIo, blob_sha: &str, bytes: &[u8]) {
    let clean = blob_sha.trim().to_ascii_lowercase();
    if is_valid_git_sha(&clean) && bytes.len() <= MAX_CACHE_BLOB_BYTES {
        let store = IoStore(io);
        let ts = next_cache_ts(io);
        BLOB_CACHE.put_bytes(&store, &clean, bytes, ts);
    }
}

pub fn clear_cache(io: &dyn GitHubIo) {
    for index_key in [
        "mem.sync.tree.idx",
        "mem.sync.blob.idx",
        "tree.idx.json",
        "blob.idx.json",
    ] {
        if let Some(raw) = io.storage_read(index_key)
            && let Ok(val) = serde_json::from_slice::<Value>(&raw)
            && let Some(arr) = val.get("entries").and_then(Value::as_array)
        {
            for item in arr {
                if let Some(k) = item.get("k").and_then(Value::as_str) {
                    io.storage_delete(k);
                }
            }
        }
        io.storage_delete(index_key);
    }
}

struct RepoMeta {
    default_branch: String,
    can_push: bool,
}

fn verify_private_repo_meta(
    io: &dyn GitHubIo,
    target: &GitHubTarget,
    token: &str,
    require_push: bool,
) -> Result<RepoMeta, PluginError> {
    let headers = github_headers(token)?;
    let (status, resp_headers, body) = io.http_json(
        "GET",
        &repo_url(target, ""),
        headers,
        None,
        DEFAULT_TIMEOUT_MS,
    )?;
    if status != 200 {
        return Err(map_github_error(
            status,
            &resp_headers,
            &body,
            "检查仓库信息",
        ));
    }
    let is_private = body
        .get("private")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !is_private {
        return Err(PluginError::new(
            "capability-denied",
            format!(
                "安全拦截：GitHub 仓库 `{}` 是公开仓库，ZenPie 跨设备同步严禁绑定公开仓库，请改为私有仓库后再试",
                target.slug()
            ),
        ));
    }
    let can_push = body
        .pointer("/permissions/push")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    if require_push && !can_push {
        return Err(PluginError::new(
            "unauthorized",
            format!(
                "当前 GitHub Token 对 `{}` 仅有只读权限，请授予 Contents 读写权限",
                target.slug()
            ),
        ));
    }
    let default_branch = body
        .get("default_branch")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&target.branch)
        .to_string();
    Ok(RepoMeta {
        default_branch,
        can_push,
    })
}

pub fn verify_private_repo(
    io: &dyn GitHubIo,
    target: &GitHubTarget,
    token: &str,
) -> Result<RepoCheckResult, PluginError> {
    Ok(verify_private_repo_with_probe(io, target, token)?.0)
}

fn verify_private_repo_with_probe(
    io: &dyn GitHubIo,
    target: &GitHubTarget,
    token: &str,
) -> Result<(RepoCheckResult, RefProbe), PluginError> {
    let meta = verify_private_repo_meta(io, target, token, true)?;
    let probe = probe_branch_ref(io, target, token)?;
    let head_commit = match &probe {
        RefProbe::Commit(sha) => Some(sha.clone()),
        RefProbe::BranchMissing | RefProbe::RepoEmpty => None,
    };
    Ok((
        RepoCheckResult {
            owner: target.owner.clone(),
            repo: target.repo.clone(),
            branch: target.branch.clone(),
            default_branch: meta.default_branch,
            is_private: true,
            can_push: meta.can_push,
            head_commit,
        },
        probe,
    ))
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RefProbe {
    Commit(String),
    BranchMissing,
    RepoEmpty,
}

fn probe_branch_ref(
    io: &dyn GitHubIo,
    target: &GitHubTarget,
    token: &str,
) -> Result<RefProbe, PluginError> {
    let headers = github_headers(token)?;
    let ref_path = format!("/git/ref/heads/{}", encode_branch_ref(&target.branch));
    let (status, resp_headers, body) = io.http_json(
        "GET",
        &repo_url(target, &ref_path),
        headers,
        None,
        DEFAULT_TIMEOUT_MS,
    )?;
    let expected_ref = format!("refs/heads/{}", target.branch);
    match status {
        200 => match &body {
            Value::Array(items) => {
                let matched = items.iter().find(|item| {
                    item.get("ref")
                        .and_then(Value::as_str)
                        .is_some_and(|r| r == expected_ref)
                });
                let Some(entry) = matched else {
                    return Ok(RefProbe::BranchMissing);
                };
                let sha = entry
                    .pointer("/object/sha")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| is_valid_git_sha(s))
                    .ok_or_else(|| {
                        PluginError::internal("GitHub 返回的分支 ref 缺少有效 commit SHA")
                    })?;
                Ok(RefProbe::Commit(sha.to_string()))
            }
            Value::Object(_) => {
                if let Some(ref_name) = body.get("ref").and_then(Value::as_str)
                    && ref_name != expected_ref
                {
                    return Ok(RefProbe::BranchMissing);
                }
                let sha = body
                    .pointer("/object/sha")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| is_valid_git_sha(s))
                    .ok_or_else(|| {
                        PluginError::internal("GitHub 返回的分支 ref 缺少有效 commit SHA")
                    })?;
                Ok(RefProbe::Commit(sha.to_string()))
            }
            _ => Err(PluginError::internal("GitHub 返回的分支 ref 格式无效")),
        },
        404 => Ok(RefProbe::BranchMissing),
        409 => Ok(RefProbe::RepoEmpty),
        _ => Err(map_github_error(
            status,
            &resp_headers,
            &body,
            "读取远端分支引用",
        )),
    }
}

pub fn fetch_head(
    io: &dyn GitHubIo,
    target: &GitHubTarget,
    token: &str,
) -> Result<Option<String>, PluginError> {
    let checked = verify_private_repo(io, target, token)?;
    Ok(checked.head_commit)
}

fn fetch_tree_index_from_remote(
    io: &dyn GitHubIo,
    target: &GitHubTarget,
    token: &str,
    commit_sha: &str,
) -> Result<BTreeMap<String, String>, PluginError> {
    if let Some(cached) = load_cached_tree_index(io, commit_sha) {
        return Ok(cached);
    }
    let headers = github_headers(token)?;
    let path = format!("/git/trees/{}?recursive=1", percent_encode(commit_sha));
    let (status, resp_headers, body) = io.http_json(
        "GET",
        &repo_url(target, &path),
        headers,
        None,
        DEFAULT_TIMEOUT_MS,
    )?;
    if status != 200 {
        return Err(map_github_error(
            status,
            &resp_headers,
            &body,
            "读取远端文件树",
        ));
    }
    if body
        .get("truncated")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return Err(PluginError::internal(
            "远端同步仓库文件数过多（GitHub Tree 响应被截断），请清理仓库中与 ZenPie 无关的大目录",
        ));
    }
    let entries = body
        .get("tree")
        .and_then(Value::as_array)
        .ok_or_else(|| PluginError::internal("GitHub 返回的 tree 格式无效"))?;
    let mut index = BTreeMap::new();
    for entry in entries {
        if entry.get("type").and_then(Value::as_str) != Some("blob") {
            continue;
        }
        let Some(rel) = entry.get("path").and_then(Value::as_str) else {
            continue;
        };
        if rel != ".gitignore" && is_excluded_sync_path(rel) {
            continue;
        }
        let Some(sha) = entry
            .get("sha")
            .and_then(Value::as_str)
            .filter(|s| is_valid_git_sha(s))
        else {
            continue;
        };
        if index.len() > MAX_TREE_FILES {
            return Err(PluginError::internal(format!(
                "远端同步仓库受管文件数超过上限（{MAX_TREE_FILES}）"
            )));
        }
        index.insert(rel.to_string(), sha.to_string());
    }
    save_cached_tree_index(io, commit_sha, &index);
    Ok(index)
}

fn fetch_blobs_graphql_batch(
    io: &dyn GitHubIo,
    target: &GitHubTarget,
    token: &str,
    batch: &[(String, String)],
) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    if batch.is_empty() {
        return out;
    }
    let Ok(headers) = github_headers(token) else {
        return out;
    };
    let mut fields = String::new();
    for (i, (_, sha)) in batch.iter().enumerate() {
        if is_valid_git_sha(sha) {
            fields.push_str(&format!(
                "b{i}: object(oid: \"{sha}\") {{ ... on Blob {{ isBinary text }} }} "
            ));
        }
    }
    let query = format!(
        "query($owner: String!, $repo: String!) {{ repository(owner: $owner, name: $repo) {{ {fields}}} }}"
    );
    let payload = json!({
        "query": query,
        "variables": { "owner": target.owner, "repo": target.repo },
    });
    let Ok((status, _, body)) = io.http_json(
        "POST",
        &format!("{GITHUB_API_BASE}/graphql"),
        headers,
        Some(&payload),
        DEFAULT_TIMEOUT_MS,
    ) else {
        return out;
    };
    if status != 200 {
        return out;
    }
    let Some(repo_obj) = body.pointer("/data/repository").and_then(Value::as_object) else {
        return out;
    };
    for (i, (_, sha)) in batch.iter().enumerate() {
        let Some(node) = repo_obj.get(&format!("b{i}")).and_then(Value::as_object) else {
            continue;
        };
        if node.get("isBinary").and_then(Value::as_bool) != Some(false) {
            continue;
        }
        let Some(text) = node.get("text").and_then(Value::as_str) else {
            continue;
        };
        let bytes = text.as_bytes();
        if bytes.len() <= MAX_BLOB_BYTES && git_blob_sha1(bytes) == *sha {
            save_cached_blob(io, sha, bytes);
            out.insert(sha.clone(), bytes.to_vec());
        }
    }
    out
}

fn fetch_blob_bytes(
    io: &dyn GitHubIo,
    target: &GitHubTarget,
    token: &str,
    blob_sha: &str,
) -> Result<Vec<u8>, PluginError> {
    if let Some(cached) = load_cached_blob(io, blob_sha) {
        return Ok(cached);
    }
    let headers = github_headers(token)?;
    let path = format!("/git/blobs/{}", percent_encode(blob_sha));
    let (status, resp_headers, body) = io.http_json(
        "GET",
        &repo_url(target, &path),
        headers,
        None,
        DEFAULT_TIMEOUT_MS,
    )?;
    if status != 200 {
        return Err(map_github_error(
            status,
            &resp_headers,
            &body,
            "下载远端同步文件",
        ));
    }
    let encoding = body
        .get("encoding")
        .and_then(Value::as_str)
        .unwrap_or("base64");
    let content = body
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let bytes = if encoding.eq_ignore_ascii_case("base64") {
        b64_decode(content).ok_or_else(|| PluginError::internal("解码 GitHub Blob Base64 失败"))?
    } else {
        content.as_bytes().to_vec()
    };
    if bytes.len() > MAX_BLOB_BYTES {
        return Err(PluginError::internal(format!(
            "远端文件体积超出上限（{} > {MAX_BLOB_BYTES} 字节）",
            bytes.len()
        )));
    }
    save_cached_blob(io, blob_sha, &bytes);
    Ok(bytes)
}

pub fn read_tree(
    io: &dyn GitHubIo,
    target: &GitHubTarget,
    token: &str,
    commit_sha: &str,
    cache_only: bool,
) -> Result<TreeReadResult, PluginError> {
    if !is_valid_git_sha(commit_sha) {
        return Err(PluginError::invalid_input(format!(
            "无效的 commit SHA `{commit_sha}`"
        )));
    }
    if cache_only {
        let Some(index) = load_cached_tree_index(io, commit_sha) else {
            return Ok(TreeReadResult {
                cached: false,
                files: BTreeMap::new(),
            });
        };
        let mut files = BTreeMap::new();
        for (rel, sha) in index {
            if rel == ".gitignore" {
                continue;
            }
            let Some(bytes) = load_cached_blob(io, &sha) else {
                return Ok(TreeReadResult {
                    cached: false,
                    files: BTreeMap::new(),
                });
            };
            files.insert(rel, bytes);
        }
        return Ok(TreeReadResult {
            cached: true,
            files,
        });
    }

    verify_private_repo_meta(io, target, token, false)?;
    let index = fetch_tree_index_from_remote(io, target, token, commit_sha)?;
    let mut files = BTreeMap::new();
    let mut uncached: Vec<(String, String)> = Vec::new();
    for (rel, sha) in index {
        if rel == ".gitignore" {
            continue;
        }
        if let Some(bytes) = load_cached_blob(io, &sha) {
            files.insert(rel, bytes);
        } else {
            uncached.push((rel, sha));
        }
    }

    if uncached.len() >= 4 {
        let mut remaining = Vec::new();
        for chunk in uncached.chunks(GRAPHQL_BLOB_BATCH_SIZE) {
            let fetched = fetch_blobs_graphql_batch(io, target, token, chunk);
            for (rel, sha) in chunk {
                if let Some(bytes) = fetched.get(sha) {
                    files.insert(rel.clone(), bytes.clone());
                } else {
                    remaining.push((rel.clone(), sha.clone()));
                }
            }
        }
        uncached = remaining;
    }

    if uncached.len() > MAX_REST_BLOB_FETCHES {
        return Err(PluginError::internal(format!(
            "远端未缓存二进制文件数过多（{} > {MAX_REST_BLOB_FETCHES}），已中止以避免请求超时",
            uncached.len()
        )));
    }
    for (rel, sha) in uncached {
        let bytes = fetch_blob_bytes(io, target, token, &sha)?;
        files.insert(rel, bytes);
    }
    Ok(TreeReadResult {
        cached: true,
        files,
    })
}

enum BootstrapOutcome {
    Created(String),
    Conflict,
}

fn bootstrap_empty_repo(
    io: &dyn GitHubIo,
    target: &GitHubTarget,
    token: &str,
) -> Result<BootstrapOutcome, PluginError> {
    let headers = github_headers(token)?;
    let payload = json!({
        "message": "chore(sync): initialize ZenPie sync repository",
        "content": b64_encode(DEFAULT_GITIGNORE.as_bytes()),
        "branch": target.branch,
        "committer": {
            "name": "ZenPie Sync",
            "email": "sync@zenpie.local",
        },
    });
    let (status, resp_headers, body) = io.http_json(
        "PUT",
        &repo_url(target, "/contents/.gitignore"),
        headers,
        Some(&payload),
        DEFAULT_TIMEOUT_MS,
    )?;
    if status == 422 || status == 409 {
        return Ok(BootstrapOutcome::Conflict);
    }
    if status != 200 && status != 201 {
        return Err(map_github_error(
            status,
            &resp_headers,
            &body,
            "初始化空私有仓库",
        ));
    }
    let sha = body
        .pointer("/commit/sha")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| is_valid_git_sha(s))
        .ok_or_else(|| PluginError::internal("初始化空仓库后未返回有效 commit SHA"))?;
    Ok(BootstrapOutcome::Created(sha.to_string()))
}

fn create_remote_blob(
    io: &dyn GitHubIo,
    target: &GitHubTarget,
    token: &str,
    bytes: &[u8],
) -> Result<String, PluginError> {
    let headers = github_headers(token)?;
    let payload = json!({
        "content": b64_encode(bytes),
        "encoding": "base64",
    });
    let (status, resp_headers, body) = io.http_json(
        "POST",
        &repo_url(target, "/git/blobs"),
        headers,
        Some(&payload),
        DEFAULT_TIMEOUT_MS,
    )?;
    if status != 201 && status != 200 {
        return Err(map_github_error(
            status,
            &resp_headers,
            &body,
            "上传同步文件对象",
        ));
    }
    let sha = body
        .get("sha")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| is_valid_git_sha(s))
        .ok_or_else(|| PluginError::internal("创建 Git Blob 后未返回有效 SHA"))?;
    save_cached_blob(io, sha, bytes);
    Ok(sha.to_string())
}

pub fn commit_and_push(
    io: &dyn GitHubIo,
    params: &CommitPushParams<'_>,
) -> Result<CommitPushResult, PluginError> {
    for rel in params.files.keys() {
        if rel != ".gitignore" && is_excluded_sync_path(rel) {
            return Err(PluginError::new(
                "capability-denied",
                format!("禁止同步受排除或非法路径：{rel}"),
            ));
        }
    }

    let (_checked, probe) = verify_private_repo_with_probe(io, params.target, params.token)?;

    let (parent_commit, branch_exists) = match params.base_commit {
        Some(base) => {
            if !is_valid_git_sha(base) {
                return Err(PluginError::invalid_input(format!(
                    "无效的基线 commit SHA `{base}`"
                )));
            }
            (Some(base.to_string()), true)
        }
        None => match probe {
            RefProbe::Commit(_) => {
                return Ok(CommitPushResult {
                    commit: None,
                    non_fast_forward: true,
                    uploaded_blobs: 0,
                    reused_blobs: 0,
                });
            }
            RefProbe::RepoEmpty => match bootstrap_empty_repo(io, params.target, params.token)? {
                BootstrapOutcome::Created(init_sha) => (Some(init_sha), true),
                BootstrapOutcome::Conflict => {
                    return Ok(CommitPushResult {
                        commit: None,
                        non_fast_forward: true,
                        uploaded_blobs: 0,
                        reused_blobs: 0,
                    });
                }
            },
            RefProbe::BranchMissing => (None, false),
        },
    };

    let existing_tree = match &parent_commit {
        Some(base) => {
            fetch_tree_index_from_remote(io, params.target, params.token, base).unwrap_or_default()
        }
        None => BTreeMap::new(),
    };

    let mut tree_entries = Vec::with_capacity(params.files.len() + 1);
    let mut next_tree_index = BTreeMap::new();
    let mut uploaded_blobs = 0usize;
    let mut reused_blobs = 0usize;
    let mut inline_total_bytes = 0usize;
    let mut rest_blob_uploads = 0usize;

    let gitignore_bytes = DEFAULT_GITIGNORE.as_bytes();
    let gitignore_local_sha = git_blob_sha1(gitignore_bytes);
    if existing_tree
        .get(".gitignore")
        .is_some_and(|s| s == &gitignore_local_sha)
    {
        tree_entries.push(json!({
            "path": ".gitignore",
            "mode": "100644",
            "type": "blob",
            "sha": gitignore_local_sha,
        }));
    } else {
        inline_total_bytes = inline_total_bytes.saturating_add(gitignore_bytes.len());
        tree_entries.push(json!({
            "path": ".gitignore",
            "mode": "100644",
            "type": "blob",
            "content": DEFAULT_GITIGNORE,
        }));
    }
    next_tree_index.insert(".gitignore".into(), gitignore_local_sha);

    for (rel, bytes) in params.files {
        if rel == ".gitignore" {
            continue;
        }
        let local_sha = git_blob_sha1(bytes);
        if existing_tree.get(rel).is_some_and(|s| s == &local_sha) {
            reused_blobs += 1;
            save_cached_blob(io, &local_sha, bytes);
            next_tree_index.insert(rel.clone(), local_sha.clone());
            tree_entries.push(json!({
                "path": rel,
                "mode": "100644",
                "type": "blob",
                "sha": local_sha,
            }));
            continue;
        }
        uploaded_blobs += 1;
        if bytes.len() <= INLINE_BLOB_MAX_BYTES
            && inline_total_bytes.saturating_add(bytes.len()) <= INLINE_TREE_TOTAL_BUDGET
            && let Ok(text) = std::str::from_utf8(bytes)
        {
            inline_total_bytes = inline_total_bytes.saturating_add(bytes.len());
            save_cached_blob(io, &local_sha, bytes);
            next_tree_index.insert(rel.clone(), local_sha);
            tree_entries.push(json!({
                "path": rel,
                "mode": "100644",
                "type": "blob",
                "content": text,
            }));
            continue;
        }
        rest_blob_uploads += 1;
        if rest_blob_uploads > MAX_REST_BLOB_FETCHES {
            return Err(PluginError::internal(format!(
                "本次变更的二进制或大文件数量超过单次提交上限（{MAX_REST_BLOB_FETCHES}）"
            )));
        }
        let blob_sha = create_remote_blob(io, params.target, params.token, bytes)?;
        next_tree_index.insert(rel.clone(), blob_sha.clone());
        tree_entries.push(json!({
            "path": rel,
            "mode": "100644",
            "type": "blob",
            "sha": blob_sha,
        }));
    }

    let tree_headers = github_headers(params.token)?;
    let (tree_status, tree_resp_headers, tree_body) = io.http_json(
        "POST",
        &repo_url(params.target, "/git/trees"),
        tree_headers,
        Some(&json!({ "tree": tree_entries })),
        DEFAULT_TIMEOUT_MS,
    )?;
    if tree_status != 201 && tree_status != 200 {
        return Err(map_github_error(
            tree_status,
            &tree_resp_headers,
            &tree_body,
            "创建 Git Tree",
        ));
    }
    let tree_sha = tree_body
        .get("sha")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| is_valid_git_sha(s))
        .ok_or_else(|| PluginError::internal("创建 Git Tree 后未返回有效 SHA"))?;

    let parents: Vec<&str> = parent_commit.iter().map(String::as_str).collect();
    let commit_headers = github_headers(params.token)?;
    let commit_payload = json!({
        "message": params.message,
        "tree": tree_sha,
        "parents": parents,
        "author": {
            "name": "ZenPie Sync",
            "email": "sync@zenpie.local",
        },
    });
    let (commit_status, commit_resp_headers, commit_body) = io.http_json(
        "POST",
        &repo_url(params.target, "/git/commits"),
        commit_headers,
        Some(&commit_payload),
        DEFAULT_TIMEOUT_MS,
    )?;
    if commit_status != 201 && commit_status != 200 {
        return Err(map_github_error(
            commit_status,
            &commit_resp_headers,
            &commit_body,
            "创建 Git 提交",
        ));
    }
    let new_commit_sha = commit_body
        .get("sha")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| is_valid_git_sha(s))
        .ok_or_else(|| PluginError::internal("创建 Git Commit 后未返回有效 SHA"))?
        .to_string();

    let ref_headers = github_headers(params.token)?;
    let (ref_status, ref_resp_headers, ref_body) = if branch_exists {
        let ref_path = format!(
            "/git/refs/heads/{}",
            encode_branch_ref(&params.target.branch)
        );
        io.http_json(
            "PATCH",
            &repo_url(params.target, &ref_path),
            ref_headers,
            Some(&json!({
                "sha": new_commit_sha,
                "force": false,
            })),
            DEFAULT_TIMEOUT_MS,
        )?
    } else {
        io.http_json(
            "POST",
            &repo_url(params.target, "/git/refs"),
            ref_headers,
            Some(&json!({
                "ref": format!("refs/heads/{}", params.target.branch),
                "sha": new_commit_sha,
            })),
            DEFAULT_TIMEOUT_MS,
        )?
    };

    if ref_status == 422 {
        return Ok(CommitPushResult {
            commit: None,
            non_fast_forward: true,
            uploaded_blobs,
            reused_blobs,
        });
    }
    if ref_status != 200 && ref_status != 201 {
        return Err(map_github_error(
            ref_status,
            &ref_resp_headers,
            &ref_body,
            "更新远端分支引用",
        ));
    }

    save_cached_tree_index(io, &new_commit_sha, &next_tree_index);
    Ok(CommitPushResult {
        commit: Some(new_commit_sha),
        non_fast_forward: false,
        uploaded_blobs,
        reused_blobs,
    })
}

#[cfg(test)]
mod tests;
