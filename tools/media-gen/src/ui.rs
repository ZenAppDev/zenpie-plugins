//! `tools-media-gen` 的 `zenpie-decl` 1.1 声明式配置表与运行状态视图。

use serde_json::{Value, json};
use zenpie_decl::{
    ConfigSchema, FieldKind, FieldSpec, PageLayout, PluginUiDescribe, SelectOption, StatusItem,
    StatusTone, StatusView,
};

fn select_opts(items: &[(&str, &str)]) -> Vec<SelectOption> {
    items
        .iter()
        .map(|(v, l)| SelectOption {
            value: (*v).into(),
            label: (*l).into(),
            description: None,
        })
        .collect()
}

/// 构造生图与生视频工具的声明式界面描述。
pub fn describe_ui(settings: &Value) -> PluginUiDescribe {
    let def_img = settings
        .get("default_image_model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("自动选择（首个可用生图模型）");
    let def_vid = settings
        .get("default_video_model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("自动选择（首个可用生视频模型）");

    let fields = vec![
        FieldSpec {
            key: "default_image_model".into(),
            label: "默认生图模型".into(),
            description: Some(
                "未在工具参数中指定 model 时优先使用，例如 openai/gpt-image-1 或 volcengine/doubao-seedream-5-0-260128；留空则自动选取首个可用生图模型。"
                    .into(),
            ),
            group: Some("生图默认配置".into()),
            kind: FieldKind::Text,
            placeholder: Some("openai/gpt-image-1".into()),
            ..FieldSpec::default()
        },
        FieldSpec {
            key: "default_image_size".into(),
            label: "默认画幅 / 尺寸".into(),
            group: Some("生图默认配置".into()),
            kind: FieldKind::Select {
                options: select_opts(&[
                    ("auto", "自动（遵循模型默认）"),
                    ("1024x1024", "1024×1024（1:1）"),
                    ("1536x1024", "1536×1024（横版 3:2）"),
                    ("1024x1536", "1024×1536（竖版 2:3）"),
                    ("16:9", "16:9（宽屏）"),
                    ("9:16", "9:16（竖屏）"),
                ]),
            },
            default: Some(json!("auto")),
            ..FieldSpec::default()
        },
        FieldSpec {
            key: "default_resolution".into(),
            label: "默认分辨率档位".into(),
            group: Some("生图默认配置".into()),
            kind: FieldKind::Select {
                options: select_opts(&[
                    ("auto", "自动（模型默认）"),
                    ("1K", "1K"),
                    ("2K", "2K"),
                    ("4K", "4K"),
                ]),
            },
            default: Some(json!("auto")),
            ..FieldSpec::default()
        },
        FieldSpec {
            key: "default_video_model".into(),
            label: "默认生视频模型".into(),
            description: Some(
                "未在工具参数中指定 model 时优先使用，例如 volcengine/doubao-seedance-1-0-pro-250528 或 minimax/MiniMax-Hailuo-02；留空则自动选取。"
                    .into(),
            ),
            group: Some("生视频默认配置".into()),
            kind: FieldKind::Text,
            placeholder: Some("volcengine/doubao-seedance-1-0-pro-250528".into()),
            ..FieldSpec::default()
        },
        FieldSpec {
            key: "default_video_size".into(),
            label: "默认视频比例 / 尺寸".into(),
            group: Some("生视频默认配置".into()),
            kind: FieldKind::Select {
                options: select_opts(&[
                    ("auto", "自动（遵循模型默认）"),
                    ("16:9", "16:9"),
                    ("9:16", "9:16"),
                    ("1:1", "1:1"),
                    ("1280x720", "1280×720（720p）"),
                ]),
            },
            default: Some(json!("auto")),
            ..FieldSpec::default()
        },
        FieldSpec {
            key: "default_video_seconds".into(),
            label: "默认视频时长（秒）".into(),
            group: Some("生视频默认配置".into()),
            kind: FieldKind::Integer {
                min: Some(1),
                max: Some(15),
            },
            advanced: true,
            ..FieldSpec::default()
        },
    ];

    let status = StatusView {
        summary: Some("通过 Slot::Provider 复用已有供应商密钥，支持同步/异步混合生图生视频".into()),
        tone: StatusTone::Ok,
        items: vec![
            StatusItem {
                label: "导出 MCP 工具".into(),
                value: "generate_image, generate_video, generation_result".into(),
                tone: StatusTone::Neutral,
                mono: true,
            },
            StatusItem {
                label: "默认生图模型".into(),
                value: def_img.into(),
                tone: StatusTone::Neutral,
                mono: true,
            },
            StatusItem {
                label: "默认生视频模型".into(),
                value: def_vid.into(),
                tone: StatusTone::Neutral,
                mono: true,
            },
        ],
        notices: Vec::new(),
    };

    PluginUiDescribe {
        layout: Some(PageLayout::FormSettings),
        config_schema: Some(ConfigSchema {
            title: Some("生图与生视频工具".into()),
            description: Some(
                "本插件不单独保存 API Key，而是自动复用已在「供应商」中配置好的生图/生视频模型与密钥池。"
                    .into(),
            ),
            module: Some("default".into()),
            fields,
            actions: Vec::new(),
        }),
        status: Some(status),
        ..PluginUiDescribe::default()
    }
}
