use std::collections::BTreeMap;

use serde_json::{Value, json};
use zenpie_plugin::guest::host;
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::wasm::http_json;
use zenpie_plugins_kit::{action_call, b64_decode, b64_encode, str_of};

use crate::github::clear_cache;
use crate::{
    CommitPushParams, GitHubIo, GitHubTarget, backend_info_json, commit_and_push, describe_ui,
    discover_tools_response, fetch_head, read_tree, resolve_github_target, verify_private_repo,
};

struct WasmGitHubIo {
    now_secs: u64,
}

impl GitHubIo for WasmGitHubIo {
    fn http_json(
        &self,
        method: &str,
        url: &str,
        headers: Vec<Value>,
        body: Option<&Value>,
        timeout_ms: u32,
    ) -> Result<(u16, Value, Value), PluginError> {
        http_json(method, url, headers, body, timeout_ms)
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

    fn now_unix_secs(&self) -> u64 {
        self.now_secs
    }
}

fn resolve_target_from_call(call: &Value) -> Result<GitHubTarget, PluginError> {
    resolve_github_target(str_of(call, "target"), str_of(call, "branch"))
}

fn resolve_token_from_call(call: &Value) -> Result<(Option<String>, String), PluginError> {
    let direct = str_of(call, "token").trim();
    if !direct.is_empty() {
        return Ok((None, direct.to_string()));
    }
    match host::keypool_acquire("github") {
        Ok((key_id, secret)) if !secret.trim().is_empty() => {
            Ok((Some(key_id), secret.trim().to_string()))
        }
        _ => Err(PluginError::new(
            "unauthorized",
            "尚未配置 GitHub 上传 Token（PAT），请在「设置 → 多设备同步」中填写 Token 后重试",
        )),
    }
}

fn report_pool_outcome<T>(key_id: Option<&str>, res: &Result<T, PluginError>) {
    let Some(kid) = key_id else {
        return;
    };
    match res {
        Ok(_) => host::keypool_report("github", kid, "ok", None),
        Err(e) if e.code == "unauthorized" => {
            host::keypool_report("github", kid, "unauthorized", None);
        }
        Err(e) if e.code == "quota-exhausted" => {
            host::keypool_report("github", kid, "quota-exhausted", e.retry_after_ms);
        }
        Err(_) => host::keypool_report("github", kid, "transient-error", None),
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
    let desc = describe_ui();
    result(serde_json::to_value(desc).map_err(|e| PluginError::internal(e.to_string())))
}

pub fn invoke_action(args: Value) -> Option<Value> {
    let (call, action) = action_call(&args);
    let now_secs = call
        .get("now_unix_secs")
        .or_else(|| args.pointer("/ctx/now_unix_secs"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let io = WasmGitHubIo { now_secs };

    match action {
        "sync-backend-info" | "remote-sync-info" => result(Ok(backend_info_json())),
        "sync-normalize-target" => result(crate::planner::normalize_target(call)),
        "sync-plan-merge" => result(crate::planner::plan_merge(call)),
        "sync-clear-cache" => {
            clear_cache(&io);
            result(Ok(json!({"cleared": true})))
        }
        "sync-remote-check" | "test_connection" => {
            let res = (|| -> Result<Value, PluginError> {
                let target = resolve_target_from_call(call)?;
                let (key_id, token) = resolve_token_from_call(call)?;
                let checked = verify_private_repo(&io, &target, &token);
                report_pool_outcome(key_id.as_deref(), &checked);
                let checked = checked?;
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
                let target = resolve_target_from_call(call)?;
                let (key_id, token) = resolve_token_from_call(call)?;
                let commit = fetch_head(&io, &target, &token);
                report_pool_outcome(key_id.as_deref(), &commit);
                let commit = commit?;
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
                    resolve_target_from_call(call).unwrap_or(GitHubTarget {
                        owner: "cached".into(),
                        repo: "cached".into(),
                        branch: "main".into(),
                    })
                } else {
                    resolve_target_from_call(call)?
                };
                let (key_id, token) = if cache_only {
                    (None, String::new())
                } else {
                    resolve_token_from_call(call)?
                };
                let out = read_tree(&io, &target, &token, commit, cache_only);
                if !cache_only {
                    report_pool_outcome(key_id.as_deref(), &out);
                }
                let out = out?;
                Ok(json!({
                    "cached": out.cached,
                    "files": encode_files_map(&out.files),
                }))
            })();
            result(res)
        }
        "sync-remote-commit-push" => {
            let res = (|| -> Result<Value, PluginError> {
                let target = resolve_target_from_call(call)?;
                let (key_id, token) = resolve_token_from_call(call)?;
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
                );
                report_pool_outcome(key_id.as_deref(), &out);
                let out = out?;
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
