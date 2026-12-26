//! `tools-git-sync`：基于纯 HTTPS GitHub REST API 的跨设备私有仓库配置同步插件（`tools` 多例槽位）。
//!
//! 职责边界：
//! - `Slot::Tools` 的 `discover-tools` 返回空列表，不污染 AI 模型的 `/mcp` 工具列表；
//! - 通过 `ui-decl#invoke-action` 暴露通用远程同步后端协议，所有远端动作统一接收 `target`
//!   （仓库地址原文：`owner/repo`、`github.com/owner/repo`、HTTPS / SSH / SCP 地址，`.git` 后缀可选）与 `branch`：
//!   - `sync-backend-info`：声明自身提供 `remote-sync` 后端能力与单输入框表单文案；
//!   - `sync-normalize-target`：解析 `target`，输出规范 `owner` / `repo` / slug 与远端地址；
//!   - `sync-plan-merge`：执行纯三方哈希比对、`latest_wins` 自动裁决与冲突摘要生成；
//!   - `sync-remote-check`：校验 Token、目标仓库存在性、`private == true` 与分支状态；
//!   - `sync-remote-fetch`：获取远端分支最新 commit SHA；
//!   - `sync-remote-read-tree`：读取指定 commit 下的受管文件树（支持 `storage` 本地缓存与离线 `cache_only`）；
//!   - `sync-remote-commit-push`：通过 GitHub Git Data API 原子提交并快进推送（自动初始化空仓，422 冲突回报 `non_fast_forward`）。
//! - 纯 Rust Core Wasm 实现，零外部 `git` CLI 与 Windows MSYS2 / DLL 依赖。

pub mod github;
pub mod planner;
pub mod ui;
#[cfg(target_arch = "wasm32")]
mod wasm;

use serde_json::{Value, json};
use zenpie_plugin::PluginError;
use zenpie_plugins_kit::hex_lower;

pub use github::{
    CommitPushParams, CommitPushResult, GitHubIo, RepoCheckResult, TreeReadResult, commit_and_push,
    fetch_head, read_tree, verify_private_repo,
};
pub use ui::describe_ui;

pub const PLUGIN_VERSION: &str = "0.0.10";
/// GitHub REST API 默认地址。
pub const GITHUB_API_BASE: &str = "https://api.github.com";
/// 默认同步分支名。
pub const DEFAULT_BRANCH: &str = "main";
/// 默认写入仓库根目录的 `.gitignore` 内容。
pub const DEFAULT_GITIGNORE: &str = ".DS_Store\nThumbs.db\n*.tmp\n*.bak\n";

/// 解析后的 GitHub 私有仓库目标。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubTarget {
    /// GitHub 用户名或组织名。
    pub owner: String,
    /// GitHub 私有仓库名。
    pub repo: String,
    /// 同步分支名。
    pub branch: String,
}

impl GitHubTarget {
    /// 规范短标识 `owner/repo`。
    pub fn slug(&self) -> String {
        format!("{}/{}", self.owner, self.repo)
    }
}

/// 校验单个 GitHub 用户名或组织名。
pub fn valid_github_owner(raw: &str) -> bool {
    let s = raw.trim();
    !s.is_empty()
        && s.len() <= 39
        && !s.starts_with('-')
        && !s.ends_with('-')
        && !s.contains("--")
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// 校验单个 GitHub 仓库名。
pub fn valid_github_repo(raw: &str) -> bool {
    let s = raw.trim();
    !s.is_empty()
        && s.len() <= 100
        && s != "."
        && s != ".."
        && !s.contains("..")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// 校验同步分支名。
pub fn normalize_branch(raw: &str) -> Result<String, PluginError> {
    let branch = raw.trim();
    let effective = if branch.is_empty() {
        DEFAULT_BRANCH
    } else {
        branch
    };
    if effective.starts_with('/')
        || effective.ends_with('/')
        || effective.contains("..")
        || effective.contains("//")
        || effective.contains('\\')
        || effective.contains(' ')
        || effective.chars().any(char::is_control)
    {
        return Err(PluginError::invalid_input(format!(
            "同步分支名 `{effective}` 不合法"
        )));
    }
    Ok(effective.to_string())
}

/// 从 `owner/repo`、`https://github.com/owner/repo(.git)` 或 `git@github.com:owner/repo(.git)` 中解析 `(owner, repo)`。
pub fn parse_owner_repo_str(raw: &str) -> Option<(String, String)> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    let path_part = if let Some(rest) = trimmed.strip_prefix("git@github.com:") {
        rest
    } else if let Some(rest) = trimmed.strip_prefix("ssh://git@github.com/") {
        rest
    } else if let Some(rest) = trimmed
        .strip_prefix("https://github.com/")
        .or_else(|| trimmed.strip_prefix("http://github.com/"))
        .or_else(|| trimmed.strip_prefix("https://www.github.com/"))
        .or_else(|| trimmed.strip_prefix("github.com/"))
    {
        rest
    } else if !trimmed.contains("://") && !trimmed.contains('@') {
        trimmed
    } else {
        return None;
    };

    let clean = path_part.trim_matches('/');
    let mut parts = clean.split('/');
    let owner = parts.next()?.trim();
    let repo_raw = parts.next()?.trim();
    if parts.next().is_some() {
        return None;
    }
    let repo = repo_raw.strip_suffix(".git").unwrap_or(repo_raw);
    if valid_github_owner(owner) && valid_github_repo(repo) {
        Some((owner.to_string(), repo.to_string()))
    } else {
        None
    }
}

/// 解析目标 GitHub 仓库：`target` 为仓库地址原文（任意受支持格式），`branch` 为空时取默认分支。
pub fn resolve_github_target(target: &str, branch: &str) -> Result<GitHubTarget, PluginError> {
    let norm_branch = normalize_branch(branch)?;
    let raw = target.trim();
    if raw.is_empty() {
        return Err(PluginError::invalid_input(
            "尚未配置 GitHub 私有仓库，请前往「设置 → 备份与同步 → 连接设置」粘贴仓库地址",
        ));
    }
    let Some((owner, repo)) = parse_owner_repo_str(raw) else {
        return Err(PluginError::invalid_input(format!(
            "无法识别 GitHub 仓库地址 `{raw}`：请粘贴 `owner/repo`、`github.com/owner/repo` 或完整仓库 URL"
        )));
    };
    Ok(GitHubTarget {
        owner,
        repo,
        branch: norm_branch,
    })
}

fn is_windows_reserved_name(seg: &str) -> bool {
    let stem = seg.split('.').next().unwrap_or(seg);
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

fn is_safe_sync_segment(seg: &str) -> bool {
    !seg.is_empty()
        && seg != "."
        && seg != ".."
        && !seg.eq_ignore_ascii_case(".git")
        && !seg.contains(':')
        && !seg.ends_with('.')
        && !seg.ends_with(' ')
        && !seg.chars().any(char::is_control)
        && !is_windows_reserved_name(seg)
}

pub fn is_excluded_sync_path(rel: &str) -> bool {
    if rel.is_empty()
        || rel.contains('\\')
        || rel.chars().any(char::is_control)
        || rel.starts_with('/')
        || rel.ends_with('/')
        || !rel.split('/').all(is_safe_sync_segment)
    {
        return true;
    }
    let lower = rel.to_ascii_lowercase();
    for forbidden in [
        "master.key",
        "sync.key",
        "sync-git.token",
        "network.toml",
        "instance.json",
        "trust-ledger.toml",
        "agent-trust-ledger.toml",
        "desktop-agent-keys.json",
    ] {
        if lower == forbidden || lower.ends_with(&format!("/{forbidden}")) {
            return true;
        }
    }
    for ext in [".wasm", ".dylib", ".so", ".dll", ".exe", ".key", ".token"] {
        if lower.ends_with(ext) {
            return true;
        }
    }
    false
}

/// 计算标准 Git Blob SHA-1（`sha1("blob <len>\0<bytes>")`），纯 Rust 零外部依赖。
pub fn git_blob_sha1(data: &[u8]) -> String {
    let header = format!("blob {}\0", data.len());
    let mut input = Vec::with_capacity(header.len() + data.len());
    input.extend_from_slice(header.as_bytes());
    input.extend_from_slice(data);
    hex_lower(&sha1_digest(&input))
}

/// FIPS 180-4 SHA-1 摘要（仅用于计算 Git Blob 对象标识，不用于密码学签名或加密）。
fn sha1_digest(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity((data.len() + 9).div_ceil(64) * 64);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for block in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 80];
        for (i, chunk) in block.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*chunk);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }

        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDCu32),
                _ => (b ^ c ^ d, 0xCA62C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }

    let mut out = [0u8; 20];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

/// 声明远程同步后端元信息（供宿主动态发现并渲染同步绑定表单，无需硬编码插件 ID 或 GitHub 文案）。
pub fn backend_info_json() -> Value {
    json!({
        "capability": "remote-sync",
        "backend": "github-api",
        "label": "GitHub 私有仓库同步",
        "version": PLUGIN_VERSION,
        "requires_token": true,
        "supports_owner_repo": false,
        "normalize_target": true,
        "plan_merge": true,
        "dialog_title": "绑定 GitHub 私有仓库",
        "dialog_description": "把仓库地址和访问令牌粘贴进来就能同步，不用在本机安装 Git。",
        "target_label": "GitHub 私有仓库",
        "target_placeholder": "直接粘贴，例如 your-name/zenpie-sync 或 github.com/your-name/zenpie-sync",
        "token_label": "GitHub 访问令牌（PAT）",
        "token_placeholder": "github_pat_… 或 ghp_…（要有私有仓库的读写权限）",
    })
}

/// 不向 `/mcp` 反射任何 AI 工具。
pub fn discover_tools_response() -> Value {
    json!({ "tools": [] })
}

// ---------- Core Wasm ABI 1.1 导出（原生目标提供空桩） ----------

zenpie_plugin::abi_section!("tools-plugin");

zenpie_plugin::export!("tools", "discover-tools", w_discover_tools);
zenpie_plugin::export!("tools", "load-tool-schema", w_load_tool_schema);
zenpie_plugin::export!("tools", "call-tool", w_call_tool);
zenpie_plugin::export!("ui-decl", "describe", w_ui_describe);
zenpie_plugin::export!("ui-decl", "render-view", w_ui_render);
zenpie_plugin::export!("ui-decl", "invoke-action", w_ui_invoke);

#[cfg(target_arch = "wasm32")]
fn w_discover_tools(args: Value) -> Option<Value> {
    wasm::discover_tools(args)
}
#[cfg(target_arch = "wasm32")]
fn w_load_tool_schema(args: Value) -> Option<Value> {
    wasm::load_tool_schema(args)
}
#[cfg(target_arch = "wasm32")]
fn w_call_tool(args: Value) -> Option<Value> {
    wasm::call_tool(args)
}
#[cfg(target_arch = "wasm32")]
fn w_ui_describe(args: Value) -> Option<Value> {
    wasm::ui_describe(args)
}
#[cfg(target_arch = "wasm32")]
fn w_ui_render(args: Value) -> Option<Value> {
    wasm::ui_describe(args)
}
#[cfg(target_arch = "wasm32")]
fn w_ui_invoke(args: Value) -> Option<Value> {
    wasm::invoke_action(args)
}

#[cfg(not(target_arch = "wasm32"))]
fn w_discover_tools(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn w_load_tool_schema(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn w_call_tool(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn w_ui_describe(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn w_ui_render(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn w_ui_invoke(_: Value) -> Option<Value> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pasted_github_addresses() {
        let want = Some(("MCapricorns".into(), "config-zenpie".into()));
        for raw in [
            "MCapricorns/config-zenpie",
            "github.com/MCapricorns/config-zenpie",
            "https://github.com/MCapricorns/config-zenpie",
            "https://github.com/MCapricorns/config-zenpie.git",
            "git@github.com:MCapricorns/config-zenpie.git",
            "ssh://git@github.com/MCapricorns/config-zenpie.git",
        ] {
            assert_eq!(parse_owner_repo_str(raw), want, "{raw}");
        }
        assert_eq!(
            parse_owner_repo_str("https://gitlab.com/alice/repo.git"),
            None
        );
        assert_eq!(parse_owner_repo_str("../evil"), None);
        assert_eq!(
            parse_owner_repo_str("github.com/alice/repo/tree/main"),
            None
        );
    }

    #[test]
    fn resolves_target_with_branch_defaults_and_errors() {
        let t1 = resolve_github_target(" github.com/alice/sync-repo ", "").expect("target");
        assert_eq!(t1.slug(), "alice/sync-repo");
        assert_eq!(t1.branch, "main");

        let t2 = resolve_github_target("git@github.com:bob/zen.git", "backup").expect("ssh");
        assert_eq!(t2.slug(), "bob/zen");
        assert_eq!(t2.branch, "backup");

        let missing = resolve_github_target("", "main").unwrap_err();
        assert!(missing.message.contains("尚未配置"));
        let bad = resolve_github_target("alice", "main").unwrap_err();
        assert!(bad.message.contains("无法识别"));
        assert!(resolve_github_target("alice/repo", "../bad").is_err());
    }

    #[test]
    fn computes_standard_git_blob_sha1() {
        // `printf 'hello\n' | git hash-object --stdin` == ce013625030ba8dba906f756967f9e9ca394464a
        assert_eq!(
            git_blob_sha1(b"hello\n"),
            "ce013625030ba8dba906f756967f9e9ca394464a"
        );
        // Empty blob == e69de29bb2d1d6434b8b29ae775ad8c2e48c5391
        assert_eq!(
            git_blob_sha1(b""),
            "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391"
        );
    }

    #[test]
    fn blocks_sensitive_and_traversal_paths() {
        assert!(is_excluded_sync_path(""));
        assert!(is_excluded_sync_path("../secret"));
        assert!(is_excluded_sync_path("/etc/passwd"));
        assert!(is_excluded_sync_path("data/sync-git.token"));
        assert!(is_excluded_sync_path("data/master.key"));
        assert!(is_excluded_sync_path("plugins/a.wasm"));
        assert!(!is_excluded_sync_path("manifest.json"));
        assert!(!is_excluded_sync_path("gateway/router.json"));
        assert!(!is_excluded_sync_path("secrets/secrets.enc.json"));
    }
}
