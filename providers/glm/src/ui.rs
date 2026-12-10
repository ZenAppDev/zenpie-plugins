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
            "label": "Region",
            "description": "Expose China (BigModel), Global (Z.ai), or both regional providers.",
            "group": "Region & Defaults",
            "kind": {
                "type": "select",
                "options": [
                    { "value": "both", "label": "Both (CN + Global)" },
                    { "value": "cn", "label": "China (open.bigmodel.cn)" },
                    { "value": "global", "label": "Global (api.z.ai)" }
                ]
            },
            "default": "both"
        }),
        json!({
            "key": "default_plan",
            "label": "Default Plan (for `glm` alias)",
            "group": "Region & Defaults",
            "kind": {
                "type": "select",
                "options": [
                    { "value": "coding", "label": "Coding Plan" },
                    { "value": "payg", "label": "Pay As You Go" }
                ]
            },
            "default": "coding"
        }),
    ];
    if cfg.region.includes(Site::BigModel) {
        schema_fields.push(json!({
            "key": "bigmodel_coding_key",
            "label": "BigModel Coding Plan Key (CN)",
            "group": "Credentials",
            "kind": { "type": "secret", "pool": BIGMODEL_CODING.id }
        }));
        schema_fields.push(json!({
            "key": "bigmodel_payg_key",
            "label": "BigModel PAYG Key (CN)",
            "group": "Credentials",
            "kind": { "type": "secret", "pool": BIGMODEL_PAYG.id }
        }));
    }
    if cfg.region.includes(Site::Zai) {
        schema_fields.push(json!({
            "key": "zai_coding_key",
            "label": "Z.ai Coding Plan Key (Global)",
            "group": "Credentials",
            "kind": { "type": "secret", "pool": ZAI_CODING.id }
        }));
        schema_fields.push(json!({
            "key": "zai_payg_key",
            "label": "Z.ai PAYG Key (Global)",
            "group": "Credentials",
            "kind": { "type": "secret", "pool": ZAI_PAYG.id }
        }));
    }

    json!({
        "layout": "form_settings",
        "nodes": [
            {"type": "section", "title": "区域与端点选择（国内 / 国际）", "children": [
                {"type": "form", "children": [
                    {"type": "key_value", "label": "当前区域（region）", "value": cfg.region.label()},
                    {"type": "key_value", "label": "可选值", "value": "cn（国内 open.bigmodel.cn） / global（国际 api.z.ai） / both（全部）"},
                    {"type": "key_value", "label": "默认套餐（default_plan）", "value": format!("{}（可选 coding / payg，作用于别名 `glm`）", cfg.default_plan.as_str())},
                    {"type": "link", "label": "国内 BigModel API Keys 控制台", "url": "https://open.bigmodel.cn/usercenter/proj-mgmt/apikeys"},
                    {"type": "link", "label": "国际 Z.ai API Keys 控制台", "url": "https://z.ai/manage-apikey/apikey-list"}
                ]}
            ]},
            {"type": "section", "title": "当前生效 Provider 与 KeyPool", "children": [
                {"type": "table",
                 "columns": ["Provider", "区域", "计费方式", "鉴权方式", "KeyPool"],
                 "rows": provider_rows}
            ]},
            {"type": "section", "title": "网关入口与上游", "children": [
                {"type": "table",
                 "columns": ["Provider", "网关路径", "上游地址"],
                 "rows": endpoint_rows}
            ]},
            {"type": "section", "title": "OAuth 浏览器登录（Coding Plan）", "children": [
                {"type": "table",
                 "columns": ["Provider", "authorize method", "登录站点"],
                 "rows": oauth_rows}
            ]}
        ],
        "config_schema": {
            "title": "GLM / Z.ai Settings & Credentials",
            "description": "Select regional endpoints (BigModel CN / Z.ai Global) and configure isolated API Key / OAuth pools.",
            "module": "default",
            "fields": schema_fields
        },
        "actions": [
            {
                "id": "test_connection",
                "label": "Test Connection",
                "description": "Verify credentials by querying the active GLM/Z.ai models endpoint.",
                "style": "default"
            }
        ],
        "status": {
            "summary": format!("{} active providers ({}) · default plan {}", active.len(), cfg.region.as_str(), cfg.default_plan.as_str()),
            "tone": "ok",
            "items": [
                {
                    "label": "Region / Default Plan",
                    "value": format!("{} / {}", cfg.region.as_str(), cfg.default_plan.as_str()),
                    "tone": "ok",
                    "mono": true
                },
                {
                    "label": "Upstream Hosts",
                    "value": uniq_hosts.join(", "),
                    "tone": "neutral",
                    "mono": true
                },
                {
                    "label": "Active Providers",
                    "value": active.iter().map(|p| p.id).collect::<Vec<_>>().join(", "),
                    "tone": "neutral",
                    "mono": true
                }
            ],
            "notices": []
        }
    })
}
