//! `tools-git-sync` 的 `zenpie-decl` 1.1 声明式界面描述。

use serde_json::{Value, json};
use zenpie_decl::{
    ActionSpec, ActionStyle, ConfigSchema, FieldKind, FieldSpec, PageLayout, PluginUiDescribe,
    StatusItem, StatusTone, StatusView,
};

use crate::{DEFAULT_BRANCH, resolve_github_target};

/// 构造插件详情抽屉中的声明式界面描述。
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

    let target_label = match resolve_github_target(owner, repo, "", branch) {
        Ok(t) => format!("{} ({})", t.slug(), t.branch),
        Err(_) => "在「设置 → 多设备同步」中配置仓库与 Token".into(),
    };

    let fields = vec![
        FieldSpec {
            key: "github_owner".into(),
            label: "默认 GitHub 用户名（可选）".into(),
            description: Some(
                "通常直接在「设置 → 多设备同步」填写即可；此处仅作为插件默认回退值。".into(),
            ),
            group: Some("默认目标仓库".into()),
            kind: FieldKind::Text,
            placeholder: Some("例如 MCapricorns".into()),
            ..FieldSpec::default()
        },
        FieldSpec {
            key: "github_repo".into(),
            label: "默认私有仓库名（可选）".into(),
            description: Some("必须为 GitHub 私有仓库（插件会拒绝公开仓库）。".into()),
            group: Some("默认目标仓库".into()),
            kind: FieldKind::Text,
            placeholder: Some("例如 config-zenpie".into()),
            ..FieldSpec::default()
        },
        FieldSpec {
            key: "branch".into(),
            label: "默认分支".into(),
            group: Some("默认目标仓库".into()),
            kind: FieldKind::Text,
            placeholder: Some("main".into()),
            default: Some(json!(DEFAULT_BRANCH)),
            ..FieldSpec::default()
        },
        FieldSpec {
            key: "github_token_pool".into(),
            label: "GitHub Token 密钥池（可选回退）".into(),
            description: Some(
                "可在「设置 → 多设备同步」直接填写上传 Token，或在此处托管备用 PAT（需私有仓库 Contents 读写权限）。"
                    .into(),
            ),
            group: Some("认证凭据".into()),
            kind: FieldKind::Secret {
                pool: "github".into(),
            },
            ..FieldSpec::default()
        },
    ];

    PluginUiDescribe {
        layout: Some(PageLayout::FormSettings),
        config_schema: Some(ConfigSchema {
            title: Some("GitHub 私有仓库同步".into()),
            description: Some(
                "通过纯 HTTPS GitHub REST API 实现跨设备同步，零系统 Git 与 Windows MSYS2 依赖；请在「设置 → 多设备同步」绑定用户名、仓库名和上传 Token。"
                    .into(),
            ),
            module: Some("default".into()),
            fields,
            actions: Vec::new(),
        }),
        actions: vec![ActionSpec {
            id: "test_connection".into(),
            label: "测试仓库连接".into(),
            description: Some("校验 GitHub Token 与目标私有仓库连通性。".into()),
            style: ActionStyle::Primary,
            ..ActionSpec::default()
        }],
        status: Some(StatusView {
            tone: StatusTone::Ok,
            summary: Some("纯 Rust HTTPS 同步后端已就绪".into()),
            items: vec![
                StatusItem {
                    label: "传输协议".into(),
                    value: "GitHub REST API (HTTPS)".into(),
                    tone: StatusTone::Ok,
                    mono: true,
                },
                StatusItem {
                    label: "默认仓库".into(),
                    value: target_label,
                    tone: StatusTone::Neutral,
                    mono: true,
                },
            ],
            notices: Vec::new(),
        }),
        ..PluginUiDescribe::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describe_ui_is_valid_decl() {
        let desc = describe_ui(&json!({
            "github_owner": "MCapricorns",
            "github_repo": "config-zenpie",
            "branch": "main",
        }));
        assert_eq!(desc.layout, Some(PageLayout::FormSettings));
        assert!(desc.config_schema.is_some());
        assert_eq!(desc.actions.len(), 1);
        assert_eq!(desc.actions[0].id, "test_connection");
        let status = desc.status.expect("status");
        assert!(
            status
                .items
                .iter()
                .any(|i| i.value.contains("MCapricorns/config-zenpie"))
        );
    }
}
