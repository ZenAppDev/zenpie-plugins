//! `tools-web-search` 的 `zenpie-decl` 1.1 声明式配置表、密钥池声明与搜索源元数据。
//!
//! 桌面端可直接根据此 `ConfigSchema` 渲染原生表单与加密密钥池编辑器，无需在桌面端硬编码
//! `SEARCH_KIND_SPECS` 或 `SEARCH_TOOLS`。

use serde_json::{Value, json};
use zenpie_decl::{
    ActionSpec, ActionStyle, ConfigSchema, FieldKind, FieldSpec, PageLayout, PluginUiDescribe,
    StatusItem, StatusTone, StatusView, VisibleWhen,
};

use crate::{Source, default_base, global_mix_enabled, sources};

/// 供宿主或桌面端查询的声明式搜索源规格元数据（`invoke-action: "source-specs"`）。
pub fn source_specs_json() -> Value {
    json!({
        "sources": [
            {
                "kind": "anysearch",
                "label": "AnySearch",
                "default_base_url": default_base("anysearch"),
                "pool": "anysearch",
                "supports_extract": true,
                "allows_anonymous": true,
                "multi_instance": false,
            },
            {
                "kind": "tavily",
                "label": "Tavily",
                "default_base_url": default_base("tavily"),
                "pool": "tavily",
                "supports_extract": true,
                "allows_anonymous": false,
                "multi_instance": false,
            },
            {
                "kind": "exa",
                "label": "Exa",
                "default_base_url": default_base("exa"),
                "pool": "exa",
                "supports_extract": true,
                "allows_anonymous": false,
                "multi_instance": false,
            },
            {
                "kind": "brave",
                "label": "Brave Search",
                "default_base_url": default_base("brave"),
                "pool": "brave",
                "supports_extract": false,
                "allows_anonymous": false,
                "multi_instance": false,
            },
            {
                "kind": "searxng",
                "label": "SearXNG（自建）",
                "default_base_url": "",
                "pool": null,
                "supports_extract": false,
                "allows_anonymous": true,
                "multi_instance": true,
            },
        ]
    })
}

/// 构造完整的声明式界面描述（配置表 + 密钥池 + 动作 + 运行状态）。
pub fn describe_ui(settings: &Value) -> PluginUiDescribe {
    let active = sources(settings);
    let mix = global_mix_enabled(settings);
    let extract_count = active.iter().filter(|s| s.supports_extract()).count();

    let searxng_enabled = settings
        .get("searxng_enabled")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let searxng_base_url = settings
        .get("searxng_base_url")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    let searxng_missing_url = searxng_enabled && searxng_base_url.is_empty();
    let searxng_invalid_scheme = searxng_enabled
        && !searxng_base_url.is_empty()
        && !(searxng_base_url.starts_with("https://") || searxng_base_url.starts_with("http://"));

    let fields = vec![
        FieldSpec {
            key: "mix".into(),
            label: "多源融合去重（Mix）".into(),
            description: Some(
                "启用 2 个及以上搜索源时，轮转融合各源结果并按规范化 URL 去重。".into(),
            ),
            group: Some("常规策略".into()),
            kind: FieldKind::Bool,
            default: Some(json!(false)),
            ..FieldSpec::default()
        },
        FieldSpec {
            key: "anysearch_enabled".into(),
            label: "启用 AnySearch".into(),
            description: Some("支持搜索与正文抓取；未配置 Key 时也可匿名使用。".into()),
            group: Some("搜索源与密钥".into()),
            kind: FieldKind::Bool,
            default: Some(json!(false)),
            ..FieldSpec::default()
        },
        FieldSpec {
            key: "anysearch_pool".into(),
            label: "AnySearch API Key（可选）".into(),
            description: Some("留空可匿名使用；配置多把 Key 时支持自动轮换。".into()),
            group: Some("搜索源与密钥".into()),
            kind: FieldKind::Secret {
                pool: "anysearch".into(),
            },
            visible_when: Some(VisibleWhen {
                field: "anysearch_enabled".into(),
                equals: json!(true),
            }),
            ..FieldSpec::default()
        },
        FieldSpec {
            key: "anysearch_base_url".into(),
            label: "AnySearch 接口地址".into(),
            group: Some("搜索源与密钥".into()),
            kind: FieldKind::Text,
            placeholder: Some(default_base("anysearch").into()),
            advanced: true,
            visible_when: Some(VisibleWhen {
                field: "anysearch_enabled".into(),
                equals: json!(true),
            }),
            ..FieldSpec::default()
        },
        FieldSpec {
            key: "tavily_enabled".into(),
            label: "启用 Tavily".into(),
            description: Some("支持原生域名过滤与网页正文抓取（extract）；需配合下方 API Key 使用。".into()),
            group: Some("搜索源与密钥".into()),
            kind: FieldKind::Bool,
            default: Some(json!(false)),
            ..FieldSpec::default()
        },
        FieldSpec {
            key: "tavily_pool".into(),
            label: "Tavily API Key".into(),
            description: Some("添加或修改密钥后请点击底部「保存设置」以启用 Tavily 开关。".into()),
            group: Some("搜索源与密钥".into()),
            kind: FieldKind::Secret {
                pool: "tavily".into(),
            },
            visible_when: Some(VisibleWhen {
                field: "tavily_enabled".into(),
                equals: json!(true),
            }),
            ..FieldSpec::default()
        },
        FieldSpec {
            key: "tavily_base_url".into(),
            label: "Tavily 接口地址".into(),
            group: Some("搜索源与密钥".into()),
            kind: FieldKind::Text,
            placeholder: Some(default_base("tavily").into()),
            advanced: true,
            visible_when: Some(VisibleWhen {
                field: "tavily_enabled".into(),
                equals: json!(true),
            }),
            ..FieldSpec::default()
        },
        FieldSpec {
            key: "exa_enabled".into(),
            label: "启用 Exa".into(),
            description: Some("支持神经搜索、原生域名过滤与正文抓取（contents）；需配合 API Key 使用。".into()),
            group: Some("搜索源与密钥".into()),
            kind: FieldKind::Bool,
            default: Some(json!(false)),
            ..FieldSpec::default()
        },
        FieldSpec {
            key: "exa_pool".into(),
            label: "Exa API Key".into(),
            description: Some("支持多把 Key 自动轮换；添加或修改开关后请点击底部「保存设置」。".into()),
            group: Some("搜索源与密钥".into()),
            kind: FieldKind::Secret { pool: "exa".into() },
            visible_when: Some(VisibleWhen {
                field: "exa_enabled".into(),
                equals: json!(true),
            }),
            ..FieldSpec::default()
        },
        FieldSpec {
            key: "exa_base_url".into(),
            label: "Exa 接口地址".into(),
            group: Some("搜索源与密钥".into()),
            kind: FieldKind::Text,
            placeholder: Some(default_base("exa").into()),
            advanced: true,
            visible_when: Some(VisibleWhen {
                field: "exa_enabled".into(),
                equals: json!(true),
            }),
            ..FieldSpec::default()
        },
        FieldSpec {
            key: "brave_enabled".into(),
            label: "启用 Brave Search".into(),
            description: Some("高速网页搜索，不含正文抓取接口；需配合 API Key 使用。".into()),
            group: Some("搜索源与密钥".into()),
            kind: FieldKind::Bool,
            default: Some(json!(false)),
            ..FieldSpec::default()
        },
        FieldSpec {
            key: "brave_pool".into(),
            label: "Brave Search API Key".into(),
            description: Some("支持多把 Key 自动轮换；添加或修改开关后请点击底部「保存设置」。".into()),
            group: Some("搜索源与密钥".into()),
            kind: FieldKind::Secret {
                pool: "brave".into(),
            },
            visible_when: Some(VisibleWhen {
                field: "brave_enabled".into(),
                equals: json!(true),
            }),
            ..FieldSpec::default()
        },
        FieldSpec {
            key: "brave_base_url".into(),
            label: "Brave 接口地址".into(),
            group: Some("搜索源与密钥".into()),
            kind: FieldKind::Text,
            placeholder: Some(default_base("brave").into()),
            advanced: true,
            visible_when: Some(VisibleWhen {
                field: "brave_enabled".into(),
                equals: json!(true),
            }),
            ..FieldSpec::default()
        },
        FieldSpec {
            key: "searxng_enabled".into(),
            label: "启用自建 SearXNG".into(),
            description: Some("填写自建 HTTPS 实例地址并在下方授权外网域名即可匿名搜索。".into()),
            group: Some("搜索源与密钥".into()),
            kind: FieldKind::Bool,
            default: Some(json!(false)),
            ..FieldSpec::default()
        },
        FieldSpec {
            key: "searxng_base_url".into(),
            label: "SearXNG 实例地址".into(),
            group: Some("搜索源与密钥".into()),
            kind: FieldKind::Text,
            placeholder: Some("https://searx.example.org".into()),
            visible_when: Some(VisibleWhen {
                field: "searxng_enabled".into(),
                equals: json!(true),
            }),
            ..FieldSpec::default()
        },
        FieldSpec {
            key: "granted_hosts".into(),
            label: "自定义搜索域名授权".into(),
            description: Some("为自建 SearXNG 或自定义搜索代理放行主机名（例如 searx.example.org，无需填写 https://）。".into()),
            group: Some("自定义域名授权".into()),
            kind: FieldKind::AllowHosts,
            ..FieldSpec::default()
        },
    ];

    let actions = vec![ActionSpec {
        id: "test_search".into(),
        label: "测试联网搜索".into(),
        description: Some("使用当前已启用的搜索源执行一次最小连通性探测。".into()),
        style: ActionStyle::Primary,
        inputs: vec![FieldSpec {
            key: "query".into(),
            label: "测试关键词".into(),
            kind: FieldKind::Text,
            default: Some(json!("zenpie")),
            ..FieldSpec::default()
        }],
        ..ActionSpec::default()
    }];

    let active_names = if active.is_empty() {
        "未启用".to_string()
    } else {
        active
            .iter()
            .map(|s: &Source| s.id.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut notices = Vec::new();
    if searxng_missing_url {
        notices.push("已开启 SearXNG，但尚未填写「SearXNG 实例地址」，当前不会生效。".into());
    } else if searxng_invalid_scheme {
        notices.push("「SearXNG 实例地址」需以 https:// 或 http:// 开头。".into());
    }

    let status = StatusView {
        summary: Some(if active.is_empty() {
            "尚未启用任何搜索源".into()
        } else {
            format!(
                "已启用 {} 个搜索源（{} 个支持正文抓取）",
                active.len(),
                extract_count
            )
        }),
        tone: if active.is_empty() || searxng_missing_url || searxng_invalid_scheme {
            StatusTone::Warn
        } else {
            StatusTone::Ok
        },
        items: vec![
            StatusItem {
                label: "已启用搜索源".into(),
                value: active_names,
                tone: if active.is_empty() {
                    StatusTone::Warn
                } else {
                    StatusTone::Ok
                },
                mono: true,
            },
            StatusItem {
                label: "导出 MCP 工具".into(),
                value: "web_search, fetch".into(),
                tone: StatusTone::Neutral,
                mono: true,
            },
            StatusItem {
                label: "多源 Mix 融合".into(),
                value: if mix {
                    "已开启".into()
                } else {
                    "按顺序自动切换".into()
                },
                tone: StatusTone::Neutral,
                mono: false,
            },
        ],
        notices,
    };

    PluginUiDescribe {
        layout: Some(PageLayout::FormSettings),
        config_schema: Some(ConfigSchema {
            title: Some("联网搜索与正文抓取".into()),
            description: Some(
                "先开启搜索源开关并填写 API Key，再点击底部「保存设置」；在「MCP 工具」页面勾选 AI 工具即可同时启用 web_search 与 fetch。"
                    .into(),
            ),
            module: Some("default".into()),
            fields,
            actions: Vec::new(),
        }),
        actions,
        status: Some(status),
        ..PluginUiDescribe::default()
    }
}
