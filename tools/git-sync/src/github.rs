//! GitHub REST API（Git Data API + Contents API）同步传输实现。
//!
//! 所有网络与存储访问均通过 [`GitHubIo`] trait 注入，保证原生单测与真实 `wasmi` 共用同一套状态机：
//! - 每次操作均强制校验 `private == true`，拒绝向任何公开仓库读写；
//! - 远端树与 Blob 按内容哈希缓存到插件 KV 存储（`tree.<sha>`、`blob.<sha>`），支持瞬时离线状态比对；
//! - 推送时在本地计算 Git Blob SHA-1，未变更文件直接复用远端 Blob SHA，仅上传新增/修改文件；
//! - 自动识别并初始化全新的空私有仓库（409 Empty Repo -> `PUT /contents/.gitignore` -> 原子 Git Data API 提交）。

use std::collections::BTreeMap;

use serde_json::{Value, json};
use zenpie_plugin::PluginError;
use zenpie_plugins_kit::net::{LruCache, Store};
use zenpie_plugins_kit::{b64_decode, b64_encode, header, percent_encode};

use crate::{
    DEFAULT_GITIGNORE, GITHUB_API_BASE, GitHubTarget, git_blob_sha1, is_excluded_sync_path,
};

const API_VERSION: &str = "2022-11-28";
const USER_AGENT: &str = "ZenPie-Git-Sync/0.0.4";
const DEFAULT_TIMEOUT_MS: u32 = 30_000;
const MAX_BLOB_BYTES: usize = 4 * 1024 * 1024;
const MAX_TREE_FILES: usize = 512;
const TREE_CACHE: LruCache = LruCache::new("tree.idx.json", "tree.c.", 32);
const BLOB_CACHE: LruCache = LruCache::new("blob.idx.json", "blob.c.", 256);

/// GitHub API 所需 I/O 抽象（Wasm 走宿主 `http-send` + `storage_*`，原生单测走内存桩）。
pub trait GitHubIo {
    /// 发起 JSON HTTP 请求，返回 `(status, body_json)`。
    fn http_json(
        &self,
        method: &str,
        url: &str,
        headers: Vec<Value>,
        body: Option<&Value>,
        timeout_ms: u32,
    ) -> Result<(u16, Value), PluginError>;

    /// 读取插件隔离存储中的原始字节。
    fn storage_read(&self, key: &str) -> Option<Vec<u8>>;

    /// 写入插件隔离存储中的原始字节。
    fn storage_write(&self, key: &str, data: &[u8]) -> Result<(), PluginError>;

    /// 删除插件隔离存储中的键（供有界 LRU 淘汰旧树/旧 Blob）。
    fn storage_delete(&self, _key: &str) {}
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

fn map_github_error(status: u16, body: &Value, context: &str) -> PluginError {
    let msg = api_message(body);
    match status {
        401 => PluginError::new(
            "unauthorized",
            format!("GitHub Token 无效或已过期（{context}：{msg}）"),
        ),
        403 => PluginError::new(
            "unauthorized",
            format!("GitHub Token 权限不足或触发限流（{context}：{msg}）"),
        ),
        404 => PluginError::invalid_input(format!(
            "未找到目标 GitHub 仓库或资源，请确认用户名、仓库名正确且 Token 拥有该私有仓库的 Contents 读写权限（{context}：{msg}）"
        )),
        429 => {
            PluginError::quota_exhausted(format!("GitHub API 请求过于频繁（{msg}）"), Some(60_000))
        }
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
    let raw = TREE_CACHE.get_bytes(&store, &clean, 0)?;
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
        TREE_CACHE.put_bytes(&store, &clean, &bytes, 1);
    }
}

fn load_cached_blob(io: &dyn GitHubIo, blob_sha: &str) -> Option<Vec<u8>> {
    let clean = blob_sha.trim().to_ascii_lowercase();
    if !is_valid_git_sha(&clean) {
        return None;
    }
    let store = IoStore(io);
    BLOB_CACHE.get_bytes(&store, &clean, 0)
}

fn save_cached_blob(io: &dyn GitHubIo, blob_sha: &str, bytes: &[u8]) {
    let clean = blob_sha.trim().to_ascii_lowercase();
    if is_valid_git_sha(&clean) {
        let store = IoStore(io);
        BLOB_CACHE.put_bytes(&store, &clean, bytes, 1);
    }
}

/// 核验仓库存在、为私有仓库（`private == true`）且 Token 可访问；同时探测目标分支当前提交。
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
    let headers = github_headers(token)?;
    let (status, body) = io.http_json(
        "GET",
        &repo_url(target, ""),
        headers,
        None,
        DEFAULT_TIMEOUT_MS,
    )?;
    if status != 200 {
        return Err(map_github_error(status, &body, "检查仓库信息"));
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
    if !can_push {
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
            default_branch,
            is_private: true,
            can_push,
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
    let (status, body) = io.http_json(
        "GET",
        &repo_url(target, &ref_path),
        headers,
        None,
        DEFAULT_TIMEOUT_MS,
    )?;
    match status {
        200 => {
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
        404 => Ok(RefProbe::BranchMissing),
        409 => Ok(RefProbe::RepoEmpty),
        _ => Err(map_github_error(status, &body, "读取远端分支引用")),
    }
}

/// 核验私有仓库并读取目标分支最新 commit SHA（空仓或分支未建立返回 `None`）。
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
    let (status, body) = io.http_json(
        "GET",
        &repo_url(target, &path),
        headers,
        None,
        DEFAULT_TIMEOUT_MS,
    )?;
    if status != 200 {
        return Err(map_github_error(status, &body, "读取远端文件树"));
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
    let (status, body) = io.http_json(
        "GET",
        &repo_url(target, &path),
        headers,
        None,
        DEFAULT_TIMEOUT_MS,
    )?;
    if status != 200 {
        return Err(map_github_error(status, &body, "下载远端同步文件"));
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

/// 读取指定 commit 下的全部受管文件（`cache_only = true` 时零网络请求，仅从本地 KV 缓存返回）。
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

    let index = fetch_tree_index_from_remote(io, target, token, commit_sha)?;
    let mut files = BTreeMap::new();
    for (rel, sha) in index {
        if rel == ".gitignore" {
            continue;
        }
        let bytes = fetch_blob_bytes(io, target, token, &sha)?;
        files.insert(rel, bytes);
    }
    Ok(TreeReadResult {
        cached: true,
        files,
    })
}

fn bootstrap_empty_repo(
    io: &dyn GitHubIo,
    target: &GitHubTarget,
    token: &str,
) -> Result<String, PluginError> {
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
    let (status, body) = io.http_json(
        "PUT",
        &repo_url(target, "/contents/.gitignore"),
        headers,
        Some(&payload),
        DEFAULT_TIMEOUT_MS,
    )?;
    if status != 200 && status != 201 {
        return Err(map_github_error(status, &body, "初始化空私有仓库"));
    }
    let sha = body
        .pointer("/commit/sha")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| is_valid_git_sha(s))
        .ok_or_else(|| PluginError::internal("初始化空仓库后未返回有效 commit SHA"))?;
    Ok(sha.to_string())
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
    let (status, body) = io.http_json(
        "POST",
        &repo_url(target, "/git/blobs"),
        headers,
        Some(&payload),
        DEFAULT_TIMEOUT_MS,
    )?;
    if status != 201 && status != 200 {
        return Err(map_github_error(status, &body, "上传同步文件对象"));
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

/// 通过 GitHub Git Data API 原子创建树、提交并快进更新目标分支引用。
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

    // 1. 强校验私有仓库与写权限（复用同一次分支探测结果，避免 base_commit 为 None 时重复请求 ref）
    let (_checked, probe) = verify_private_repo_with_probe(io, params.target, params.token)?;

    // 2. 确定父提交与分支创建方式（自动初始化空仓，并发变更返回 non_fast_forward）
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
            RefProbe::RepoEmpty => {
                let init_sha = bootstrap_empty_repo(io, params.target, params.token)?;
                (Some(init_sha), true)
            }
            RefProbe::BranchMissing => (None, false),
        },
    };

    // 3. 获取已有树索引以便复用未修改文件的 Blob SHA-1
    let existing_tree = match &parent_commit {
        Some(base) => {
            fetch_tree_index_from_remote(io, params.target, params.token, base).unwrap_or_default()
        }
        None => BTreeMap::new(),
    };

    // 4. 组装完整目标文件集（包含默认 .gitignore），未变更文件（含 .gitignore）直接复用远端 Blob SHA-1
    let mut tree_entries = Vec::with_capacity(params.files.len() + 1);
    let mut next_tree_index = BTreeMap::new();
    let mut uploaded_blobs = 0usize;
    let mut reused_blobs = 0usize;

    let gitignore_bytes = DEFAULT_GITIGNORE.as_bytes();
    let gitignore_local_sha = git_blob_sha1(gitignore_bytes);
    let gitignore_sha = if existing_tree
        .get(".gitignore")
        .is_some_and(|s| s == &gitignore_local_sha)
    {
        gitignore_local_sha
    } else {
        create_remote_blob(io, params.target, params.token, gitignore_bytes)?
    };
    next_tree_index.insert(".gitignore".into(), gitignore_sha.clone());
    tree_entries.push(json!({
        "path": ".gitignore",
        "mode": "100644",
        "type": "blob",
        "sha": gitignore_sha,
    }));

    for (rel, bytes) in params.files {
        if rel == ".gitignore" {
            continue;
        }
        let local_sha = git_blob_sha1(bytes);
        let blob_sha = if existing_tree.get(rel).is_some_and(|s| s == &local_sha) {
            reused_blobs += 1;
            save_cached_blob(io, &local_sha, bytes);
            local_sha
        } else {
            uploaded_blobs += 1;
            create_remote_blob(io, params.target, params.token, bytes)?
        };
        next_tree_index.insert(rel.clone(), blob_sha.clone());
        tree_entries.push(json!({
            "path": rel,
            "mode": "100644",
            "type": "blob",
            "sha": blob_sha,
        }));
    }

    // 5. 创建完整 Tree（不传 base_tree，使已删除路径自动从仓库移除）
    let tree_headers = github_headers(params.token)?;
    let (tree_status, tree_body) = io.http_json(
        "POST",
        &repo_url(params.target, "/git/trees"),
        tree_headers,
        Some(&json!({ "tree": tree_entries })),
        DEFAULT_TIMEOUT_MS,
    )?;
    if tree_status != 201 && tree_status != 200 {
        return Err(map_github_error(tree_status, &tree_body, "创建 Git Tree"));
    }
    let tree_sha = tree_body
        .get("sha")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| is_valid_git_sha(s))
        .ok_or_else(|| PluginError::internal("创建 Git Tree 后未返回有效 SHA"))?;

    // 6. 创建 Commit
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
    let (commit_status, commit_body) = io.http_json(
        "POST",
        &repo_url(params.target, "/git/commits"),
        commit_headers,
        Some(&commit_payload),
        DEFAULT_TIMEOUT_MS,
    )?;
    if commit_status != 201 && commit_status != 200 {
        return Err(map_github_error(
            commit_status,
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

    // 7. 快进更新或新建分支引用（force = false，绝不强推覆盖）
    let ref_headers = github_headers(params.token)?;
    let (ref_status, ref_body) = if branch_exists {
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
        return Err(map_github_error(ref_status, &ref_body, "更新远端分支引用"));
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
mod tests {
    use std::cell::RefCell;
    use std::collections::VecDeque;

    use super::*;

    struct MockIo {
        replies: RefCell<VecDeque<(u16, Value)>>,
        requests: RefCell<Vec<(String, String)>>,
        storage: RefCell<BTreeMap<String, Vec<u8>>>,
    }

    impl MockIo {
        fn new(replies: Vec<(u16, Value)>) -> Self {
            Self {
                replies: RefCell::new(replies.into()),
                requests: RefCell::new(Vec::new()),
                storage: RefCell::new(BTreeMap::new()),
            }
        }
    }

    impl GitHubIo for MockIo {
        fn http_json(
            &self,
            method: &str,
            url: &str,
            _headers: Vec<Value>,
            _body: Option<&Value>,
            _timeout_ms: u32,
        ) -> Result<(u16, Value), PluginError> {
            self.requests
                .borrow_mut()
                .push((method.to_string(), url.to_string()));
            Ok(self
                .replies
                .borrow_mut()
                .pop_front()
                .expect("unexpected http call"))
        }

        fn storage_read(&self, key: &str) -> Option<Vec<u8>> {
            self.storage.borrow().get(key).cloned()
        }

        fn storage_write(&self, key: &str, data: &[u8]) -> Result<(), PluginError> {
            self.storage
                .borrow_mut()
                .insert(key.to_string(), data.to_vec());
            Ok(())
        }

        fn storage_delete(&self, key: &str) {
            self.storage.borrow_mut().remove(key);
        }
    }

    fn sha(ch: char) -> String {
        ch.to_string().repeat(40)
    }

    fn target() -> GitHubTarget {
        GitHubTarget {
            owner: "MCapricorns".into(),
            repo: "config-zenpie".into(),
            branch: "main".into(),
        }
    }

    #[test]
    fn rejects_public_repository() {
        let io = MockIo::new(vec![(
            200,
            json!({"private": false, "default_branch": "main", "permissions": {"push": true}}),
        )]);
        let err = verify_private_repo(&io, &target(), "ghp_test123").expect_err("public rejected");
        assert_eq!(err.code, "capability-denied");
        assert!(err.message.contains("公开仓库"));
    }

    #[test]
    fn bootstraps_empty_repo_and_pushes_atomically() {
        let init_sha = sha('1');
        let gitignore_sha = git_blob_sha1(DEFAULT_GITIGNORE.as_bytes());
        let manifest_sha = sha('3');
        let tree_sha = sha('4');
        let commit_sha = sha('5');

        let io = MockIo::new(vec![
            // verify_private_repo_with_probe -> GET repo + single GET ref (409 empty)
            (
                200,
                json!({"private": true, "default_branch": "main", "permissions": {"push": true}}),
            ),
            (409, json!({"message": "Git Repository is empty."})),
            // bootstrap_empty_repo -> PUT contents/.gitignore
            (201, json!({"commit": {"sha": init_sha}})),
            // fetch_tree_index_from_remote(init_sha) already has matching .gitignore -> reused without POST /git/blobs!
            (
                200,
                json!({"truncated": false, "tree": [{"path": ".gitignore", "type": "blob", "sha": gitignore_sha}]}),
            ),
            // POST blob manifest.json
            (201, json!({"sha": manifest_sha})),
            // POST tree
            (201, json!({"sha": tree_sha})),
            // POST commit
            (201, json!({"sha": commit_sha})),
            // PATCH ref
            (200, json!({"object": {"sha": commit_sha}})),
        ]);

        let mut files = BTreeMap::new();
        files.insert("manifest.json".into(), b"{\"schema_version\":1}\n".to_vec());
        let res = commit_and_push(
            &io,
            &CommitPushParams {
                target: &target(),
                token: "ghp_test123",
                base_commit: None,
                files: &files,
                message: "sync: init",
            },
        )
        .expect("push ok");
        assert_eq!(res.commit.as_deref(), Some(commit_sha.as_str()));
        assert!(!res.non_fast_forward);
        assert_eq!(res.uploaded_blobs, 1);
        assert_eq!(res.reused_blobs, 0);

        // Immediately cached for offline read_tree!
        let cached = read_tree(&io, &target(), "ghp_test123", &commit_sha, true).expect("cached");
        assert!(cached.cached);
        assert_eq!(
            cached.files.get("manifest.json").map(Vec::as_slice),
            Some(&b"{\"schema_version\":1}\n"[..])
        );
    }

    #[test]
    fn reuses_unchanged_blobs_and_reports_non_fast_forward_on_422() {
        let base_sha = sha('a');
        let unchanged_bytes = b"{\"v\":1}\n".to_vec();
        let unchanged_blob_sha = git_blob_sha1(&unchanged_bytes);
        let new_blob_sha = sha('b');
        let gitignore_sha = sha('c');
        let tree_sha = sha('d');
        let commit_sha = sha('e');

        let io = MockIo::new(vec![
            (
                200,
                json!({"private": true, "default_branch": "main", "permissions": {"push": true}}),
            ),
            (200, json!({"object": {"sha": base_sha}})),
            // remote tree at base_sha contains gateway/router.json with matching git blob sha1
            (
                200,
                json!({
                    "truncated": false,
                    "tree": [
                        {"path": "gateway/router.json", "type": "blob", "sha": unchanged_blob_sha}
                    ]
                }),
            ),
            // POST blob .gitignore
            (201, json!({"sha": gitignore_sha})),
            // Only gateway/policy.json should be uploaded; router.json is reused!
            (201, json!({"sha": new_blob_sha})),
            (201, json!({"sha": tree_sha})),
            (201, json!({"sha": commit_sha})),
            // 422 non-fast-forward
            (422, json!({"message": "Update is not a fast forward"})),
        ]);

        let mut files = BTreeMap::new();
        files.insert("gateway/router.json".into(), unchanged_bytes);
        files.insert("gateway/policy.json".into(), b"{\"p\":2}\n".to_vec());

        let res = commit_and_push(
            &io,
            &CommitPushParams {
                target: &target(),
                token: "ghp_test123",
                base_commit: Some(&base_sha),
                files: &files,
                message: "sync: update",
            },
        )
        .expect("nff result");
        assert!(res.non_fast_forward);
        assert!(res.commit.is_none());
        assert_eq!(res.reused_blobs, 1);
        assert_eq!(res.uploaded_blobs, 1);
    }
}
