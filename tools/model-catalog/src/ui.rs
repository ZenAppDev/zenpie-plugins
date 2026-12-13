//! `tools-model-catalog` 的 `zenpie-decl` 1.1 声明式界面描述。

use serde_json::{Value, json};
use zenpie_decl::{
    ActionSpec, ActionStyle, ConfigSchema, FieldKind, FieldSpec, PageLayout, PluginUiDescribe,
    StatusItem, StatusTone, StatusView,
};

use crate::catalog::{CatalogMeta, DEFAULT_TTL_SECS, MODELS_DEV_URL, effective_ttl_secs};

/// 构造插件详情抽屉中的声明式界面描述。
pub fn describe_ui(settings: &Value, meta: &CatalogMeta) -> PluginUiDescribe {
    let ttl = effective_ttl_secs(settings);
    let (tone, summary) = if meta.populated() {
        if meta.last_error.is_some() {
            (
                StatusTone::Warn,
                format!(
                    "已缓存 {} 个厂商 / {} 个模型（最近同步出错，当前使用离线缓存）",
                    meta.provider_count, meta.model_count
                ),
            )
        } else {
            (
                StatusTone::Ok,
                format!(
                    "已就绪：{} 个厂商 / {} 个模型（models.dev + 离线矩阵）",
                    meta.provider_count, meta.model_count
                ),
            )
        }
    } else if meta.last_error.is_some() {
        (
            StatusTone::Warn,
            "尚未成功同步 models.dev，当前仅使用离线能力矩阵".to_string(),
        )
    } else {
        (
            StatusTone::Neutral,
            "尚未同步 models.dev 目录（当前使用离线厂商推理矩阵）".to_string(),
        )
    };

    let fetched_label = if meta.fetched_at > 0 {
        zenpie_plugins_kit::format_unix_secs_rfc3339(meta.fetched_at as i64)
    } else {
        "未同步".into()
    };

    let mut items = vec![
        StatusItem {
            label: "数据源".into(),
            value: MODELS_DEV_URL.into(),
            tone: StatusTone::Neutral,
            mono: true,
        },
        StatusItem {
            label: "缓存模型数".into(),
            value: format!(
                "{} 个模型 / {} 个厂商",
                meta.model_count, meta.provider_count
            ),
            tone: if meta.populated() {
                StatusTone::Ok
            } else {
                StatusTone::Neutral
            },
            mono: true,
        },
        StatusItem {
            label: "最近同步".into(),
            value: fetched_label,
            tone: StatusTone::Neutral,
            mono: true,
        },
    ];
    if let Some(etag) = &meta.etag {
        items.push(StatusItem {
            label: "ETag".into(),
            value: etag.clone(),
            tone: StatusTone::Neutral,
            mono: true,
        });
    }

    let notices = meta
        .last_error
        .as_ref()
        .map(|err| vec![format!("上次拉取失败：{err}")])
        .unwrap_or_default();

    PluginUiDescribe {
        layout: Some(PageLayout::FormSettings),
        config_schema: Some(ConfigSchema {
            title: Some("模型目录与能力元数据（models.dev）".into()),
            description: Some(
                "通过流式零 DOM 解析同步 models.dev 开放模型元数据，并结合内置离线推理档位矩阵为全部供应商补充上下文限制、模态、价格、发布日期及能力分类标签。"
                    .into(),
            ),
            module: Some("default".into()),
            fields: vec![FieldSpec {
                key: "ttl_secs".into(),
                label: "目录缓存有效期（秒）".into(),
                description: Some("超过有效期后网关自动刷新时将重新检查 models.dev（支持 ETag 304 零传输）。".into()),
                group: Some("同步策略".into()),
                kind: FieldKind::Number {
                    min: Some(60.0),
                    max: None,
                },
                default: Some(json!(DEFAULT_TTL_SECS)),
                placeholder: Some(ttl.to_string()),
                ..FieldSpec::default()
            }],
            actions: Vec::new(),
        }),
        actions: vec![ActionSpec {
            id: "model-catalog-refresh".into(),
            label: "立即同步 models.dev 目录".into(),
            description: Some("流式拉取最新 models.dev/api.json 并更新本地紧凑索引。".into()),
            style: ActionStyle::Primary,
            ..ActionSpec::default()
        }],
        status: Some(StatusView {
            tone,
            summary: Some(summary),
            items,
            notices,
        }),
        ..PluginUiDescribe::default()
    }
}
