use serde_json::{Value, json};

use crate::{
    BIGMODEL_CODING, BIGMODEL_PAYG, CHAT_PATH, MESSAGES_PATH, PlanKind, PluginSettings,
    RESPONSES_PATH, Site, ZAI_CODING, ZAI_PAYG, visible_providers,
};

/// 声明式设置页（`form_settings` 模板）：展示国内/国际区域选择、KeyPool、端点与 OAuth 登录方式。
pub fn describe(settings: &Value) -> Value {
    let cfg = PluginSettings::parse(settings).unwrap_or_default();
    let active = visible_providers(cfg);

    let provider_rows: Vec<Value> = active
        .iter()
        .map(|p| {
            json!([
                p.id,
                if p.site == Site::BigModel {
                    "国内（CN）"
                } else {
                    "国际（Global）"
                },
                if p.plan == PlanKind::Coding {
                    "Coding Plan"
                } else {
                    "Pay As You Go"
                },
                p.auth_methods().join(" / "),
                format!("provider-glm/{}", p.id)
            ])
        })
        .collect();

    let mut endpoint_rows = Vec::new();
    for p in &active {
        endpoint_rows.push(json!([
            p.id,
            CHAT_PATH,
            format!("{}/chat/completions", p.openai_base())
        ]));
        if let Some(resp_base) = p.responses_base() {
            endpoint_rows.push(json!([
                p.id,
                RESPONSES_PATH,
                format!("{resp_base}/responses")
            ]));
        }
        endpoint_rows.push(json!([
            p.id,
            MESSAGES_PATH,
            format!("{}/v1/messages", p.anthropic_base())
        ]));
    }

    let mut oauth_rows = Vec::new();
    if cfg.region.includes(Site::BigModel) {
        oauth_rows.push(json!([
            BIGMODEL_CODING.id,
            "bigmodel / zai_cn / team / zai_cn_team",
            "bigmodel.cn 或 zchat.z.ai（国内）"
        ]));
    }
    if cfg.region.includes(Site::Zai) {
        oauth_rows.push(json!([ZAI_CODING.id, "zai / team", "chat.z.ai（国际）"]));
    }

    let hosts: Vec<&str> = active
        .iter()
        .map(|p| match p.site {
            Site::BigModel => "open.bigmodel.cn",
            Site::Zai => "api.z.ai",
        })
        .collect();
    let mut uniq_hosts = Vec::new();
    for h in hosts {
        if !uniq_hosts.contains(&h) {
            uniq_hosts.push(h);
        }
    }

    let mut schema_fields = vec![
        json!({
            "key": "region",
            "label": "服务区域",
            "description": "选择启用国内站（BigModel）、国际站（Z.ai）或同时启用。",
            "group": "区域与默认套餐",
            "kind": {
                "type": "select",
                "options": [
                    { "value": "both", "label": "同时启用（国内 + 国际）" },
                    { "value": "cn", "label": "仅国内站（open.bigmodel.cn）" },
                    { "value": "global", "label": "仅国际站（api.z.ai）" }
                ]
            },
            "default": "both"
        }),
        json!({
            "key": "default_plan",
            "label": "默认套餐（用于 glm 简写）",
            "group": "区域与默认套餐",
            "kind": {
                "type": "select",
                "options": [
                    { "value": "coding", "label": "Coding Plan（编程套餐）" },
                    { "value": "payg", "label": "Pay As You Go（按量付费）" }
                ]
            },
            "default": "coding"
        }),
    ];
    if cfg.region.includes(Site::BigModel) {
        schema_fields.push(json!({
            "key": "bigmodel_coding_key",
            "label": "智谱国内 Coding Plan 密钥",
            "group": "密钥配置",
            "kind": { "type": "secret", "pool": BIGMODEL_CODING.id }
        }));
        schema_fields.push(json!({
            "key": "bigmodel_payg_key",
            "label": "智谱国内按量付费密钥",
            "group": "密钥配置",
            "kind": { "type": "secret", "pool": BIGMODEL_PAYG.id }
        }));
    }
    if cfg.region.includes(Site::Zai) {
        schema_fields.push(json!({
            "key": "zai_coding_key",
            "label": "Z.ai 国际 Coding Plan 密钥",
            "group": "密钥配置",
            "kind": { "type": "secret", "pool": ZAI_CODING.id }
        }));
        schema_fields.push(json!({
            "key": "zai_payg_key",
            "label": "Z.ai 国际按量付费密钥",
            "group": "密钥配置",
            "kind": { "type": "secret", "pool": ZAI_PAYG.id }
        }));
    }

    let plan_label = if cfg.default_plan == PlanKind::Coding {
        "Coding Plan"
    } else {
        "按量付费"
    };

    json!({
        "layout": "form_settings",
        "nodes": [
            {"type": "section", "title": "区域与站点选择（国内 / 国际）", "children": [
                {"type": "form", "children": [
                    {"type": "key_value", "label": "当前区域（region）", "value": cfg.region.label()},
                    {"type": "key_value", "label": "可选值", "value": "cn（国内 open.bigmodel.cn） / global（国际 api.z.ai） / both（全部）"},
                    {"type": "key_value", "label": "默认套餐（default_plan）", "value": format!("{}（可选 coding / payg，作用于别名 `glm`）", cfg.default_plan.as_str())},
                    {"type": "link", "label": "国内 BigModel API 密钥控制台", "url": "https://open.bigmodel.cn/usercenter/proj-mgmt/apikeys"},
                    {"type": "link", "label": "国际 Z.ai API 密钥控制台", "url": "https://z.ai/manage-apikey/apikey-list"}
                ]}
            ]},
            {"type": "section", "title": "当前生效渠道与密钥标识", "children": [
                {"type": "table",
                 "columns": ["供应商", "区域", "计费方式", "登录方式", "密钥标识"],
                 "rows": provider_rows}
            ]},
            {"type": "section", "title": "接口与上游地址", "children": [
                {"type": "table",
                 "columns": ["供应商", "网关路径", "上游地址"],
                 "rows": endpoint_rows}
            ]},
            {"type": "section", "title": "浏览器授权登录（Coding Plan）", "children": [
                {"type": "table",
                 "columns": ["供应商", "登录方式", "登录站点"],
                 "rows": oauth_rows}
            ]}
        ],
        "config_schema": {
            "title": "智谱 GLM / Z.ai 设置与密钥",
            "description": "选择国内（BigModel）或国际（Z.ai）站点，按套餐分别保存 API 密钥或浏览器登录凭据。",
            "module": "default",
            "fields": schema_fields
        },
        "actions": [
            {
                "id": "test_connection",
                "label": "测试连接",
                "description": "请求当前已启用站点的模型列表接口，验证凭据是否可用。",
                "style": "default"
            }
        ],
        "status": {
            "summary": format!("已启用 {} 个渠道（{}）· 默认套餐 {plan_label}", active.len(), cfg.region.label()),
            "tone": "ok",
            "items": [
                {
                    "label": "区域 / 默认套餐",
                    "value": format!("{} / {plan_label}", cfg.region.label()),
                    "tone": "ok",
                    "mono": false
                },
                {
                    "label": "上游域名",
                    "value": uniq_hosts.join(", "),
                    "tone": "neutral",
                    "mono": true
                },
                {
                    "label": "已启用渠道",
                    "value": active.iter().map(|p| p.id).collect::<Vec<_>>().join(", "),
                    "tone": "neutral",
                    "mono": true
                }
            ],
            "notices": []
        }
    })
}
