//! Wasm 运行期绑定：`tools` 空导出与 `ui-decl` 远程同步动作分发。

use std::collections::BTreeMap;

use serde_json::{Value, json};
use zenpie_plugin::guest::host;
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::wasm::{http_json, settings};
use zenpie_plugins_kit::{action_call, b64_decode, b64_encode, str_of};

use crate::{
    CommitPushParams, GitHubIo, GitHubTarget, backend_info_json, commit_and_push, describe_ui,
    discover_tools_response, fetch_head, read_tree, resolve_github_target, verify_private_repo,
};

struct WasmGitHubIo;

impl GitHubIo for WasmGitHubIo {
    fn http_json(
        &self,
        method: &str,
        url: &str,
        headers: Vec<Value>,
        body: Option<&Value>,
        timeout_ms: u32,
    ) -> Result<(u16, Value), PluginError> {
        let (status, _resp_headers, json_body) = http_json(method, url, headers, body, timeout_ms)?;
        Ok((status, json_body))
    }

    fn storage_read(&self, key: &str) -> Option<Vec<u8>> {
        host::storage_read(key).ok().flatten()
    }

    fn storage_write(&self, key: &str, data: &[u8]) -> Result<(), PluginError> {
        host::storage_write(key, data)
    }

    fn storage_delete(&self, key: &str) {
        let _ = host::storage_delete(key);
    }
}

fn resolve_target_from_call(
    call: &Value,
    mod_settings: &Value,
) -> Result<GitHubTarget, PluginError> {
    let owner = str_of(call, "owner");
    let repo = str_of(call, "repo");
    let remote_url = str_of(call, "remote_url");
    let branch = str_of(call, "branch");

    let eff_owner = if owner.trim().is_empty() {
        str_of(mod_settings, "github_owner")
    } else {
        owner
    };
    let eff_repo = if repo.trim().is_empty() {
        str_of(mod_settings, "github_repo")
    } else {
        repo
    };
    let eff_branch = if branch.trim().is_empty() {
        str_of(mod_settings, "branch")
    } else {
        branch
    };
    resolve_github_target(eff_owner, eff_repo, remote_url, eff_branch)
}

fn resolve_token_from_call(call: &Value) -> Result<String, PluginError> {
    let direct = str_of(call, "token").trim();
    if !direct.is_empty() {
        return Ok(direct.to_string());
    }
    match host::keypool_acquire("github") {
        Ok((_, secret)) if !secret.trim().is_empty() => Ok(secret.trim().to_string()),
        _ => Err(PluginError::new(
            "unauthorized",
            "尚未配置 GitHub 上传 Token（PAT），请在「设置 → 多设备同步」中填写 Token 后重试",
        )),
    }
}

fn decode_files_map(val: Option<&Value>) -> Result<BTreeMap<String, Vec<u8>>, PluginError> {
    let mut out = BTreeMap::new();
    let Some(obj) = val.and_then(Value::as_object) else {
        return Ok(out);
    };
    for (path, b64_val) in obj {
        let Some(b64_str) = b64_val.as_str() else {
            return Err(PluginError::invalid_input(format!(
                "文件 `{path}` 内容必须为 Base64 字符串"
            )));
        };
        let bytes = b64_decode(b64_str).ok_or_else(|| {
            PluginError::invalid_input(format!("文件 `{path}` 的 Base64 内容无效"))
        })?;
        out.insert(path.clone(), bytes);
    }
    Ok(out)
}

fn encode_files_map(files: &BTreeMap<String, Vec<u8>>) -> Value {
    let mut obj = serde_json::Map::with_capacity(files.len());
    for (path, bytes) in files {
        obj.insert(path.clone(), Value::String(b64_encode(bytes)));
    }
    Value::Object(obj)
}

pub fn discover_tools(_args: Value) -> Option<Value> {
    result(Ok(discover_tools_response()))
}

pub fn load_tool_schema(args: Value) -> Option<Value> {
    let tool = str_of(&args, "tool").trim();
    result(Err(PluginError::unsupported(format!(
        "tools-git-sync 不提供 MCP 工具 `{tool}`"
    ))))
}

pub fn call_tool(args: Value) -> Option<Value> {
    let tool = str_of(&args, "tool").trim();
    result(Err(PluginError::unsupported(format!(
        "tools-git-sync 不提供 MCP 工具 `{tool}`"
    ))))
}

pub fn ui_describe(_args: Value) -> Option<Value> {
    let desc = describe_ui(&settings("default"));
    result(serde_json::to_value(desc).map_err(|e| PluginError::internal(e.to_string())))
}

pub fn invoke_action(args: Value) -> Option<Value> {
    let (call, action) = action_call(&args);
    let mod_settings = settings("default");
    let io = WasmGitHubIo;

    match action {
        "sync-backend-info" | "remote-sync-info" => result(Ok(backend_info_json())),
        "sync-normalize-target" => result(crate::planner::normalize_target(call)),
        "sync-plan-merge" => result(crate::planner::plan_merge(call)),
        "sync-remote-check" | "test_connection" => {
            let res = (|| -> Result<Value, PluginError> {
                let target = resolve_target_from_call(call, &mod_settings)?;
                let token = resolve_token_from_call(call)?;
                let checked = verify_private_repo(&io, &target, &token)?;
                let branch_desc = match &checked.head_commit {
                    Some(sha) => format!(
                        "分支 {} 已有提交 {}",
                        checked.branch,
                        &sha[..8.min(sha.len())]
                    ),
                    None => format!("空私有仓库（首次推送将自动初始化 {} 分支）", checked.branch),
                };
                Ok(json!({
                    "ok": true,
                    "owner": checked.owner,
                    "repo": checked.repo,
                    "slug": format!("{}/{}", checked.owner, checked.repo),
                    "branch": checked.branch,
                    "default_branch": checked.default_branch,
                    "private": checked.is_private,
                    "can_push": checked.can_push,
                    "head_commit": checked.head_commit,
                    "message": format!("连接成功：私有仓库 {}/{}（{branch_desc}）", checked.owner, checked.repo),
                }))
            })();
            result(res)
        }
        "sync-remote-fetch" => {
            let res = (|| -> Result<Value, PluginError> {
                let target = resolve_target_from_call(call, &mod_settings)?;
                let token = resolve_token_from_call(call)?;
                let commit = fetch_head(&io, &target, &token)?;
                Ok(json!({
                    "commit": commit,
                    "empty": commit.is_none(),
                }))
            })();
            result(res)
        }
        "sync-remote-read-tree" => {
            let res = (|| -> Result<Value, PluginError> {
                let commit = str_of(call, "commit").trim();
                let cache_only = call
                    .get("cache_only")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let target = if cache_only {
                    resolve_target_from_call(call, &mod_settings).unwrap_or(GitHubTarget {
                        owner: "cached".into(),
                        repo: "cached".into(),
                        branch: "main".into(),
                    })
                } else {
                    resolve_target_from_call(call, &mod_settings)?
                };
                let token = if cache_only {
                    String::new()
                } else {
                    resolve_token_from_call(call)?
                };
                let out = read_tree(&io, &target, &token, commit, cache_only)?;
                Ok(json!({
                    "cached": out.cached,
                    "files": encode_files_map(&out.files),
                }))
            })();
            result(res)
        }
        "sync-remote-commit-push" => {
            let res = (|| -> Result<Value, PluginError> {
                let target = resolve_target_from_call(call, &mod_settings)?;
                let token = resolve_token_from_call(call)?;
                let base_commit = call
                    .get("base_commit")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let files = decode_files_map(call.get("files"))?;
                let message = str_of(call, "message").trim();
                let commit_msg = if message.is_empty() {
                    "sync: update ZenPie configuration"
                } else {
                    message
                };
                let out = commit_and_push(
                    &io,
                    &CommitPushParams {
                        target: &target,
                        token: &token,
                        base_commit,
                        files: &files,
                        message: commit_msg,
                    },
                )?;
                Ok(json!({
                    "commit": out.commit,
                    "non_fast_forward": out.non_fast_forward,
                    "uploaded_blobs": out.uploaded_blobs,
                    "reused_blobs": out.reused_blobs,
                }))
            })();
            result(res)
        }
        other => result(Err(PluginError::unsupported(format!(
            "tools-git-sync 不支持动作 `{other}`"
        )))),
    }
}
