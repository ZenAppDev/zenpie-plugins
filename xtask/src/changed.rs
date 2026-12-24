//! 按 Git 变更文件列表计算受影响的 Rust crate 与 Core Wasm 插件集合，供 CI 增量构建/单测复用。

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

use crate::PluginDir;

/// 增量影响范围计算结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AffectedPlan {
    /// 是否需要全量构建与全量测试（例如工作区根配置或共享运行库 `kit` 变更）。
    pub full_workspace: bool,
    /// 需要跑 `cargo clippy` 与 `cargo test` 的 workspace package 名称列表（`full_workspace == false` 时使用）。
    pub rust_packages: Vec<String>,
    /// 需要编译/校验/打包 Core Wasm 的插件 ID 列表（`full_workspace == false` 时使用）。
    pub wasm_plugin_ids: Vec<String>,
}

fn is_markdown_only(path: &str) -> bool {
    path.ends_with(".md")
}

/// 根据相对仓库根目录的变更路径列表推导增量执行计划。
pub fn compute_affected(changed_files: &[String], plugins: &[PluginDir]) -> AffectedPlan {
    let mut rust_packages = BTreeSet::new();
    let mut wasm_plugin_ids = BTreeSet::new();
    let mut workflow_or_tooling_touched = false;

    for raw in changed_files {
        let path = raw.trim().replace('\\', "/");
        let path = path.trim_start_matches("./");
        if path.is_empty() {
            continue;
        }

        if matches!(path, "Cargo.toml" | "Cargo.lock")
            || path.starts_with(".cargo/")
            || (path.starts_with("kit/") && !is_markdown_only(path))
        {
            return AffectedPlan {
                full_workspace: true,
                rust_packages: Vec::new(),
                wasm_plugin_ids: Vec::new(),
            };
        }

        if is_markdown_only(path)
            || path == "LICENSE"
            || path == ".gitignore"
            || path.starts_with("catalogs/")
            || path.starts_with(".agents/")
        {
            continue;
        }

        if path.starts_with("runtimes/simple-provider/") && !is_markdown_only(path) {
            rust_packages.insert("zenpie-runtime-simple-provider".to_string());
            for p in plugins {
                if p.runtime.as_deref() == Some("simple-provider") {
                    wasm_plugin_ids.insert(p.manifest.id.clone());
                }
            }
            continue;
        }

        if path.starts_with("runtimes/profile-agent/") && !is_markdown_only(path) {
            rust_packages.insert("zenpie-runtime-profile-agent".to_string());
            for p in plugins {
                if p.runtime.as_deref() == Some("profile-agent") {
                    wasm_plugin_ids.insert(p.manifest.id.clone());
                }
            }
            continue;
        }

        if path.starts_with("xtask/") {
            rust_packages.insert("xtask".to_string());
            workflow_or_tooling_touched = true;
            continue;
        }

        if path.starts_with("test-support/") {
            rust_packages.insert("zenpie-plugins-test-support".to_string());
            workflow_or_tooling_touched = true;
            continue;
        }

        if path.starts_with(".github/workflows/") {
            rust_packages.insert("xtask".to_string());
            workflow_or_tooling_touched = true;
            continue;
        }

        let mut matched_plugin = false;
        for p in plugins {
            let prefix = format!("{}/", p.rel);
            if path == p.rel || path.starts_with(&prefix) {
                matched_plugin = true;
                wasm_plugin_ids.insert(p.manifest.id.clone());
                if let Some(crate_name) = p.build_crate() {
                    rust_packages.insert(crate_name.to_string());
                }
                break;
            }
        }
        if matched_plugin {
            continue;
        }

        // 未识别的其他代码路径保守回退全量，避免漏检
        return AffectedPlan {
            full_workspace: true,
            rust_packages: Vec::new(),
            wasm_plugin_ids: Vec::new(),
        };
    }

    if workflow_or_tooling_touched
        && wasm_plugin_ids.is_empty()
        && let Some(smoke) = plugins
            .iter()
            .find(|p| p.manifest.id == "agent-dsh")
            .or_else(|| plugins.iter().find(|p| p.build_crate().is_some()))
    {
        wasm_plugin_ids.insert(smoke.manifest.id.clone());
        if let Some(crate_name) = smoke.build_crate() {
            rust_packages.insert(crate_name.to_string());
        }
    }

    AffectedPlan {
        full_workspace: false,
        rust_packages: rust_packages.into_iter().collect(),
        wasm_plugin_ids: wasm_plugin_ids.into_iter().collect(),
    }
}

/// 调用 `git diff --name-only <base>..HEAD` 获取变更文件；若基准提交不存在或不可达则返回 `None`（由调用方回退全量）。
pub fn git_changed_files_since(repo_root: &Path, base_ref: &str) -> Option<Vec<String>> {
    let base = base_ref.trim();
    if base.is_empty() || base.chars().all(|c| c == '0') {
        return None;
    }
    let verify = Command::new("git")
        .current_dir(repo_root)
        .args(["cat-file", "-e", &format!("{base}^{{commit}}")])
        .status()
        .ok()?;
    if !verify.success() {
        return None;
    }
    let out = Command::new("git")
        .current_dir(repo_root)
        .args(["diff", "--name-only", &format!("{base}..HEAD")])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let files = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect();
    Some(files)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use zenpie_host::Manifest;

    use super::*;

    fn sample_plugins() -> Vec<PluginDir> {
        let make = |id: &str, rel: &str, slot: &str| {
            let toml = format!(
                r#"
schema_version = 1
id = "{id}"
name = "{id}"
version = "0.0.1"
abi_version = "1.0"
kind = "wasm"
activation = "lazy"
repository = "https://github.com/ZenAppDev/zenpie-plugins"
license = "MIT"
description = "test"

[[modules]]
slot = "{slot}"
name = "default"
cardinality = "multi"
"#
            );
            PluginDir {
                rel: rel.to_string(),
                dir: PathBuf::from(rel),
                manifest: Manifest::parse(&toml).expect("manifest"),
                crate_name: Some(id.to_string()),
                runtime: None,
            }
        };
        vec![
            make("agent-dsh", "agents/dsh", "agent"),
            make("provider-custom", "providers/custom", "provider"),
            make("provider-ollama", "providers/ollama", "provider"),
        ]
    }

    #[test]
    fn single_plugin_change_only_selects_that_plugin() {
        let plugins = sample_plugins();
        let plan = compute_affected(
            &[
                "providers/custom/src/ui.rs".into(),
                "providers/custom/README.md".into(),
            ],
            &plugins,
        );
        assert!(!plan.full_workspace);
        assert_eq!(plan.rust_packages, vec!["provider-custom"]);
        assert_eq!(plan.wasm_plugin_ids, vec!["provider-custom"]);
    }

    #[test]
    fn docs_and_catalog_only_skip_all_rust_and_wasm_builds() {
        let plugins = sample_plugins();
        let plan = compute_affected(
            &[
                "README.md".into(),
                "providers/ollama/README.md".into(),
                "catalogs/mcp-curated.json".into(),
            ],
            &plugins,
        );
        assert!(!plan.full_workspace);
        assert!(plan.rust_packages.is_empty());
        assert!(plan.wasm_plugin_ids.is_empty());
    }

    #[test]
    fn kit_or_workspace_manifest_triggers_full_workspace() {
        let plugins = sample_plugins();
        for f in ["kit/src/provider.rs", "Cargo.toml", "Cargo.lock"] {
            let plan = compute_affected(&[f.into()], &plugins);
            assert!(plan.full_workspace, "{f} should trigger full build");
        }
    }

    #[test]
    fn workflow_or_test_support_runs_smoke_when_no_plugin_touched() {
        let plugins = sample_plugins();
        let plan = compute_affected(
            &[
                ".github/workflows/validate.yml".into(),
                "test-support/src/lib.rs".into(),
            ],
            &plugins,
        );
        assert!(!plan.full_workspace);
        assert_eq!(
            plan.rust_packages,
            vec!["agent-dsh", "xtask", "zenpie-plugins-test-support"]
        );
        assert_eq!(plan.wasm_plugin_ids, vec!["agent-dsh"]);
    }
}
