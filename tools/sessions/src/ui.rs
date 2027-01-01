use crate::{POOL, PORT};
use serde_json::json;
use zenpie_decl::{
    ActionSpec, ActionStyle, ConfigSchema, FieldKind, FieldSpec, PageLayout, PluginUiDescribe,
    StatusView,
};

pub fn describe_ui() -> PluginUiDescribe {
    PluginUiDescribe {
        layout: Some(PageLayout::FormSettings),
        config_schema: Some(ConfigSchema {
            title: Some("本机会话检索".into()),
            description: Some("用 Node.js 22+ 运行包内 assets/sessions.cjs，指定项目、来源、Agent 和对应的调用密钥 ID（--key-id）。粘贴助手显示的配对码，保存后测试连接。".into()),
            module: Some("default".into()),
            fields: vec![
                FieldSpec {
                    key: "sessions_key".into(),
                    label: "配对码".into(),
                    kind: FieldKind::Secret { pool: POOL.into() },
                    description: Some("只保留一个有效配对码。请勿输入 ZenPie 管理密钥。".into()),
                    ..Default::default()
                },
                FieldSpec {
                    key: "port".into(),
                    label: "只读助手端口".into(),
                    kind: FieldKind::Integer { min: Some(1024), max: Some(65535) },
                    default: Some(json!(PORT)),
                    advanced: true,
                    description: Some("固定连接 127.0.0.1，端口需与助手一致。".into()),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }),
        actions: vec![ActionSpec {
            id: "test-connection".into(),
            label: "测试连接".into(),
            style: ActionStyle::Primary,
            ..Default::default()
        }],
        status: Some(StatusView {
            summary: Some("仅向可信的 Agent 分配搜索和读取工具。会话片段可能随对话发给模型。关闭助手可停止访问。".into()),
            ..Default::default()
        }),
        ..Default::default()
    }
}
