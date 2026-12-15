//! `tools-git-sync` 的 `zenpie-decl` 1.1 只读状态展示界面。
//!
//! 仓库地址、访问令牌、自动同步周期与加密恢复口令均统一在「设置 → 多设备同步」管理，
//! 插件详情抽屉只展示运行状态与配置入口指引，避免双入口配置冲突。

use serde_json::Value;
use zenpie_decl::{
    ActionSpec, ActionStyle, PageLayout, PluginUiDescribe, StatusItem, StatusTone, StatusView,
};

use crate::{DEFAULT_BRANCH, resolve_github_target};

/// 构造插件详情抽屉中的声明式状态卡片。
pub fn describe_ui(settings: &Value) -> PluginUiDescribe {
    let owner = settings
        .get("github_owner")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let repo = settings
        .get("github_repo")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let branch = settings
        .get("branch")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(DEFAULT_BRANCH);

    let mut items = vec![StatusItem {
        label: "传输方式".into(),
        value: "GitHub HTTPS 接口（无需安装本机 Git）".into(),
        tone: StatusTone::Ok,
        mono: false,
    }];
    if let Ok(t) = resolve_github_target(owner, repo, "", branch) {
        items.push(StatusItem {
            label: "兼容旧默认仓库".into(),
            value: format!("{} ({})", t.slug(), t.branch),
            tone: StatusTone::Neutral,
            mono: true,
        });
    }

    PluginUiDescribe {
        layout: Some(PageLayout::FormSettings),
        config_schema: None,
        actions: vec![ActionSpec {
            id: "test_connection".into(),
            label: "测试仓库连接".into(),
            description: Some("校验已在「设置 → 备份与同步」绑定的私有仓库与访问令牌连通性。".into()),
            style: ActionStyle::Primary,
            ..ActionSpec::default()
        }],
        status: Some(StatusView {
            tone: StatusTone::Ok,
            summary: Some("GitHub 私有仓库同步后端已就绪".into()),
            items,
            notices: vec![
                "仓库绑定、访问令牌（PAT）、自动同步频率与加密恢复口令统一在「设置 → 备份与同步」管理，无需在此重复配置。"
                    .into(),
            ],
        }),
        ..PluginUiDescribe::default()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn describe_ui_is_valid_decl() {
        let desc = describe_ui(&json!({
            "github_owner": "MCapricorns",
            "github_repo": "config-zenpie",
            "branch": "main",
        }));
        assert_eq!(desc.layout, Some(PageLayout::FormSettings));
        assert!(desc.config_schema.is_none());
        assert_eq!(desc.actions.len(), 1);
        assert_eq!(desc.actions[0].id, "test_connection");
        let status = desc.status.expect("status");
        assert!(
            status
                .items
                .iter()
                .any(|i| i.value.contains("MCapricorns/config-zenpie"))
        );
        assert!(
            status
                .notices
                .iter()
                .any(|n| n.contains("设置 → 备份与同步"))
        );
    }
}
