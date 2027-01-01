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
            title: Some("连接浏览器".into()),
            description: Some("从「工具 → 本机助手」或终端启动 zenpie-browser，把配对码填入 Chrome 或 Microsoft Edge 扩展。连接后只向可信的 Agent 分配 browser。".into()),
            module: Some("default".into()),
            fields: vec![
                FieldSpec {
                    key: "browser_key".into(),
                    label: "配对码".into(),
                    kind: FieldKind::Secret { pool: POOL.into() },
                    description: Some("本机助手自动配对。手动启动时运行 zenpie-browser --pair 查看，再将配对码填入此处。只保留一条。".into()),
                    ..Default::default()
                },
                FieldSpec {
                    key: "port".into(),
                    label: "本机桥接端口".into(),
                    kind: FieldKind::Integer { min: Some(1024), max: Some(65535) },
                    default: Some(json!(PORT)),
                    description: Some("只连接 127.0.0.1，需与桥接程序和扩展中的端口一致。".into()),
                    advanced: true,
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
            summary: Some("获授权的 Agent 可读取已登录的网页并操作独立标签。可在扩展里随时暂停。".into()),
            ..Default::default()
        }),
        ..Default::default()
    }
}
