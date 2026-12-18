//! `tools-git-sync` 的 `zenpie-decl` 1.1 只读状态展示界面。
//!
//! 仓库地址、访问令牌、自动同步周期与加密恢复口令均统一在「设置 → 备份与同步」管理，
//! 插件详情抽屉只展示后端能力说明与配置入口指引，避免双入口配置冲突。

use zenpie_decl::{
    ActionSpec, ActionStyle, PageLayout, PluginUiDescribe, StatusItem, StatusTone, StatusView,
};

/// 构造插件详情抽屉中的声明式状态卡片。
pub fn describe_ui() -> PluginUiDescribe {
    PluginUiDescribe {
        layout: Some(PageLayout::FormSettings),
        config_schema: None,
        actions: vec![ActionSpec {
            id: "test_connection".into(),
            label: "测试仓库连接".into(),
            description: Some(
                "检查「设置 → 备份与同步」里绑定的私有仓库和访问令牌能不能连上。".into(),
            ),
            style: ActionStyle::Primary,
            ..ActionSpec::default()
        }],
        status: Some(StatusView {
            tone: StatusTone::Ok,
            summary: Some("GitHub 私有仓库同步已就绪".into()),
            items: vec![
                StatusItem {
                    label: "传输方式".into(),
                    value: "直接走 GitHub 接口，不用在本机装 Git".into(),
                    tone: StatusTone::Ok,
                    mono: false,
                },
                StatusItem {
                    label: "仓库地址可以这样写".into(),
                    value: "owner/repo · github.com/owner/repo · 完整 URL".into(),
                    tone: StatusTone::Neutral,
                    mono: true,
                },
            ],
            notices: vec![
                "仓库地址粘贴一次就会自动拆出用户名和仓库名。绑定仓库、填令牌、设同步频率都在「设置 → 备份与同步」里，这里不用重复填。"
                    .into(),
            ],
        }),
        ..PluginUiDescribe::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describe_ui_is_valid_decl() {
        let desc = describe_ui();
        assert_eq!(desc.layout, Some(PageLayout::FormSettings));
        assert!(desc.config_schema.is_none());
        assert_eq!(desc.actions.len(), 1);
        assert_eq!(desc.actions[0].id, "test_connection");
        let status = desc.status.expect("status");
        assert!(status.items.iter().any(|i| i.value.contains("owner/repo")));
        assert!(
            status
                .notices
                .iter()
                .any(|n| n.contains("设置 → 备份与同步"))
        );
    }
}
