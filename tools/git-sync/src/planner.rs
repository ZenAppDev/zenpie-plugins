//! 纯三方哈希合并规划与仓库目标规范化（零明文、零秘钥接触）。
//!
//! 宿主机通过 `ui-decl#invoke-action` 调用：
//! - `sync-normalize-target`：解析仓库地址原文 `target` 与 `branch`，输出规范仓库标识与远端地址；
//! - `sync-plan-merge`：仅接收 `{base_hashes, local_hashes, remote_hashes, local_updated_at, remote_updated_at, remote_default_updated_at, policy, resolutions}`，
//!   返回三方分类（`clean` / `remote_ahead` / `local_ahead` / `converged` / `conflict`）、`latest_wins` 自动裁决与冲突摘要。

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;
use zenpie_plugins_kit::str_of;

use crate::resolve_github_target;

/// 解析并规范化远端同步目标（`target` 原文 → `owner/repo`、规范 slug 与 HTTPS 远端 URL）。
pub fn normalize_target(call: &Value) -> Result<Value, PluginError> {
    let target = resolve_github_target(str_of(call, "target"), str_of(call, "branch"))?;
    let slug = target.slug();
    Ok(json!({
        "owner": target.owner,
        "repo": target.repo,
        "slug": slug,
        "remote_url": format!("https://github.com/{slug}.git"),
        "branch": target.branch,
        "backend": "github-api",
    }))
}

fn read_hash_map(
    val: Option<&Value>,
    field: &str,
) -> Result<BTreeMap<String, String>, PluginError> {
    let mut out = BTreeMap::new();
    let Some(v) = val.filter(|v| !v.is_null()) else {
        return Ok(out);
    };
    let Some(obj) = v.as_object() else {
        return Err(PluginError::invalid_input(format!("{field} 必须是对象")));
    };
    for (k, hv) in obj {
        let Some(h) = hv.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
            return Err(PluginError::invalid_input(format!(
                "{field}.{k} 必须是非空哈希字符串"
            )));
        };
        out.insert(k.clone(), h.to_string());
    }
    Ok(out)
}

fn read_ts_map(val: Option<&Value>, field: &str) -> Result<BTreeMap<String, u64>, PluginError> {
    let mut out = BTreeMap::new();
    let Some(v) = val.filter(|v| !v.is_null()) else {
        return Ok(out);
    };
    let Some(obj) = v.as_object() else {
        return Err(PluginError::invalid_input(format!("{field} 必须是对象")));
    };
    for (k, tv) in obj {
        let Some(ts) = tv.as_u64() else {
            return Err(PluginError::invalid_input(format!(
                "{field}.{k} 必须是无符号整数时间戳"
            )));
        };
        out.insert(k.clone(), ts);
    }
    Ok(out)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Resolution {
    KeepLocal,
    AcceptRemote,
}

impl Resolution {
    const fn as_str(self) -> &'static str {
        match self {
            Self::KeepLocal => "keep_local",
            Self::AcceptRemote => "accept_remote",
        }
    }
}

struct PinnedResolution {
    choice: Resolution,
    pinned_hashes: Option<(Option<String>, Option<String>)>,
}

impl PinnedResolution {
    fn matches(&self, local_h: Option<&str>, remote_h: Option<&str>) -> bool {
        match &self.pinned_hashes {
            None => true,
            Some((l, r)) => l.as_deref() == local_h && r.as_deref() == remote_h,
        }
    }
}

fn parse_resolution_str(raw: &str, key: &str) -> Result<Resolution, PluginError> {
    match raw.trim() {
        "keep_local" => Ok(Resolution::KeepLocal),
        "accept_remote" => Ok(Resolution::AcceptRemote),
        _ => Err(PluginError::invalid_input(format!(
            "resolutions.{key} 仅支持 keep_local 或 accept_remote"
        ))),
    }
}

fn read_resolutions(
    val: Option<&Value>,
) -> Result<BTreeMap<String, PinnedResolution>, PluginError> {
    let mut out = BTreeMap::new();
    let Some(v) = val.filter(|v| !v.is_null()) else {
        return Ok(out);
    };
    let Some(obj) = v.as_object() else {
        return Err(PluginError::invalid_input("resolutions 必须是对象"));
    };
    for (k, rv) in obj {
        let entry = match rv {
            Value::String(s) => PinnedResolution {
                choice: parse_resolution_str(s, k)?,
                pinned_hashes: None,
            },
            Value::Object(m) => {
                let choice_str = m.get("choice").and_then(Value::as_str).unwrap_or_default();
                let choice = parse_resolution_str(choice_str, k)?;
                let l = m
                    .get("local_hash")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let r = m
                    .get("remote_hash")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                PinnedResolution {
                    choice,
                    pinned_hashes: Some((l, r)),
                }
            }
            _ => {
                return Err(PluginError::invalid_input(format!(
                    "resolutions.{k} 仅支持 keep_local 或 accept_remote"
                )));
            }
        };
        out.insert(k.clone(), entry);
    }
    Ok(out)
}

fn short_hash(h: Option<&str>) -> String {
    match h {
        Some(s) if s.len() > 10 => format!("{}…", &s[..10]),
        Some(s) => s.to_string(),
        None => "<none>".to_string(),
    }
}

/// 纯三方哈希合并与冲突规划（支持 `manual` / `latest_wins` / `local_wins` / `remote_wins`）。
pub fn plan_merge(call: &Value) -> Result<Value, PluginError> {
    let base = read_hash_map(call.get("base_hashes"), "base_hashes")?;
    let local = read_hash_map(call.get("local_hashes"), "local_hashes")?;
    let remote = read_hash_map(call.get("remote_hashes"), "remote_hashes")?;
    let local_ts = read_ts_map(call.get("local_updated_at"), "local_updated_at")?;
    let remote_ts = read_ts_map(call.get("remote_updated_at"), "remote_updated_at")?;
    let remote_default_ts = call
        .get("remote_default_updated_at")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let policy = match str_of(call, "policy").trim() {
        "" | "manual" => "manual",
        "latest_wins" => "latest_wins",
        "local_wins" => "local_wins",
        "remote_wins" => "remote_wins",
        other => {
            return Err(PluginError::invalid_input(format!(
                "不支持的冲突策略 `{other}`"
            )));
        }
    };
    let resolutions = read_resolutions(call.get("resolutions"))?;

    let mut all_paths: BTreeSet<String> = BTreeSet::new();
    all_paths.extend(base.keys().cloned());
    all_paths.extend(local.keys().cloned());
    all_paths.extend(remote.keys().cloned());
    all_paths.remove("manifest.json");

    let mut statuses = Map::new();
    let mut remote_ahead: Vec<String> = Vec::new();
    let mut local_ahead: Vec<String> = Vec::new();
    let mut converged: Vec<String> = Vec::new();
    let mut auto_resolutions = Map::new();
    let mut conflicts: Vec<Value> = Vec::new();
    let mut summary_lines: Vec<String> = Vec::new();

    for path in all_paths {
        let base_h = base.get(&path).cloned();
        let local_h = local.get(&path).cloned();
        let remote_h = remote.get(&path).cloned();

        let status = if local_h == base_h && remote_h == base_h {
            "clean"
        } else if local_h == base_h && remote_h != base_h {
            remote_ahead.push(path.clone());
            "remote_ahead"
        } else if local_h != base_h && remote_h == base_h {
            local_ahead.push(path.clone());
            "local_ahead"
        } else if local_h == remote_h {
            converged.push(path.clone());
            "converged"
        } else if let Some(res) = resolutions
            .get(&path)
            .filter(|r| r.matches(local_h.as_deref(), remote_h.as_deref()))
        {
            match res.choice {
                Resolution::KeepLocal => {
                    local_ahead.push(path.clone());
                    "local_ahead"
                }
                Resolution::AcceptRemote => {
                    remote_ahead.push(path.clone());
                    "remote_ahead"
                }
            }
        } else {
            let auto = match policy {
                "local_wins" => Some(Resolution::KeepLocal),
                "remote_wins" => Some(Resolution::AcceptRemote),
                "latest_wins" => {
                    let l_ts = local_ts.get(&path).copied().unwrap_or(0);
                    let r_ts = remote_ts.get(&path).copied().unwrap_or(remote_default_ts);
                    let accept_remote = if r_ts != l_ts {
                        r_ts > l_ts
                    } else {
                        remote_h.as_deref().unwrap_or("") >= local_h.as_deref().unwrap_or("")
                    };
                    Some(if accept_remote {
                        Resolution::AcceptRemote
                    } else {
                        Resolution::KeepLocal
                    })
                }
                _ => None,
            };
            match auto {
                Some(Resolution::AcceptRemote) => {
                    auto_resolutions.insert(
                        path.clone(),
                        Value::String(Resolution::AcceptRemote.as_str().to_string()),
                    );
                    remote_ahead.push(path.clone());
                    "remote_ahead"
                }
                Some(Resolution::KeepLocal) => {
                    auto_resolutions.insert(
                        path.clone(),
                        Value::String(Resolution::KeepLocal.as_str().to_string()),
                    );
                    local_ahead.push(path.clone());
                    "local_ahead"
                }
                None => {
                    let detail = format!(
                        "{path}: local={} remote={} (base={})",
                        short_hash(local_h.as_deref()),
                        short_hash(remote_h.as_deref()),
                        short_hash(base_h.as_deref()),
                    );
                    summary_lines.push(detail.clone());
                    conflicts.push(json!({
                        "path": path,
                        "base_hash": base_h,
                        "local_hash": local_h,
                        "remote_hash": remote_h,
                        "summary": detail,
                    }));
                    "conflict"
                }
            }
        };
        statuses.insert(path, Value::String(status.to_string()));
    }

    Ok(json!({
        "statuses": Value::Object(statuses),
        "remote_ahead": remote_ahead,
        "local_ahead": local_ahead,
        "converged": converged,
        "auto_resolutions": Value::Object(auto_resolutions),
        "conflicts": conflicts,
        "conflict_summary": summary_lines.join("\n"),
    }))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn normalize_target_accepts_pasted_addresses_and_rejects_invalid() {
        for raw in [
            "git@github.com:Alice/zenpie-cfg.git",
            "github.com/Alice/zenpie-cfg",
            "https://github.com/Alice/zenpie-cfg",
            "Alice/zenpie-cfg",
        ] {
            let out = normalize_target(&json!({ "target": raw, "branch": "work" })).expect(raw);
            assert_eq!(out["owner"], "Alice");
            assert_eq!(out["repo"], "zenpie-cfg");
            assert_eq!(out["slug"], "Alice/zenpie-cfg");
            assert_eq!(out["remote_url"], "https://github.com/Alice/zenpie-cfg.git");
            assert_eq!(out["branch"], "work");
            assert_eq!(out["backend"], "github-api");
        }

        let default_branch =
            normalize_target(&json!({ "target": "Bob/sync-priv" })).expect("default branch");
        assert_eq!(default_branch["slug"], "Bob/sync-priv");
        assert_eq!(default_branch["branch"], "main");

        assert!(normalize_target(&json!({ "target": "https://gitlab.com/a/b" })).is_err());
        assert!(normalize_target(&json!({})).is_err());
    }

    #[test]
    fn plan_merge_handles_all_states_manual_and_latest_wins() {
        let base = json!({
            "clean.json": "h0",
            "remote.json": "h0",
            "local.json": "h0",
            "conv.json": "h0",
            "conflict.json": "h0",
            "resolved.json": "h0",
        });
        let local = json!({
            "clean.json": "h0",
            "remote.json": "h0",
            "local.json": "h_local",
            "conv.json": "h_same",
            "conflict.json": "h_local_new",
            "resolved.json": "h_local_res",
            "manifest.json": "ignored",
        });
        let remote = json!({
            "clean.json": "h0",
            "remote.json": "h_remote",
            "local.json": "h0",
            "conv.json": "h_same",
            "conflict.json": "h_remote_new",
            "resolved.json": "h_remote_res",
        });

        let manual = plan_merge(&json!({
            "base_hashes": base,
            "local_hashes": local,
            "remote_hashes": remote,
            "policy": "manual",
            "resolutions": {"resolved.json": "keep_local"},
        }))
        .expect("manual");
        assert_eq!(manual["statuses"]["clean.json"], "clean");
        assert_eq!(manual["remote_ahead"], json!(["remote.json"]));
        assert_eq!(
            manual["local_ahead"],
            json!(["local.json", "resolved.json"])
        );
        assert_eq!(manual["converged"], json!(["conv.json"]));
        assert_eq!(manual["conflicts"].as_array().expect("conflicts").len(), 1);
        assert_eq!(manual["conflicts"][0]["path"], "conflict.json");
        assert!(
            manual["conflict_summary"]
                .as_str()
                .expect("summary")
                .contains("conflict.json")
        );

        // latest_wins: remote newer timestamp wins
        let lw_remote = plan_merge(&json!({
            "base_hashes": {"conflict.json": "h0"},
            "local_hashes": {"conflict.json": "h_l"},
            "remote_hashes": {"conflict.json": "h_r"},
            "local_updated_at": {"conflict.json": 100},
            "remote_updated_at": {"conflict.json": 200},
            "policy": "latest_wins",
        }))
        .expect("lw_remote");
        assert_eq!(lw_remote["conflicts"], json!([]));
        assert_eq!(lw_remote["remote_ahead"], json!(["conflict.json"]));
        assert_eq!(
            lw_remote["auto_resolutions"]["conflict.json"],
            "accept_remote"
        );

        // latest_wins: local newer timestamp wins
        let lw_local = plan_merge(&json!({
            "base_hashes": {"conflict.json": "h0"},
            "local_hashes": {"conflict.json": "h_l"},
            "remote_hashes": {"conflict.json": "h_r"},
            "local_updated_at": {"conflict.json": 300},
            "remote_default_updated_at": 200,
            "policy": "latest_wins",
        }))
        .expect("lw_local");
        assert_eq!(lw_local["conflicts"], json!([]));
        assert_eq!(lw_local["local_ahead"], json!(["conflict.json"]));
        assert_eq!(lw_local["auto_resolutions"]["conflict.json"], "keep_local");
    }
}
