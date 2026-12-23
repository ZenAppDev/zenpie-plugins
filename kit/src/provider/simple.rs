use serde_json::{Value, json};

use super::{AuthMethodSpec, ProviderDescriptor};

#[derive(Debug, Clone, Copy)]
pub struct SimpleProviderSpec {
    pub id: &'static str,
    pub plugin_id: &'static str,
    pub display_name: &'static str,
    pub brand_label: &'static str,
    pub short_label: &'static str,
    pub api_host: &'static str,
    pub api_base: &'static str,
    pub models_url: &'static str,
    pub console_url: &'static str,
    pub key_label: &'static str,
    pub key_description: &'static str,
    pub key_placeholder: &'static str,
    pub allowlist_group: &'static str,
    pub allowlist_description: &'static str,
    pub test_description: &'static str,
    pub models_error_prefix: &'static str,
    pub status_summary: &'static str,
    pub status_formats: Option<&'static str>,
    pub aggregator: bool,
    pub region: Option<&'static str>,
    pub quota_supported: bool,
    pub aliases: &'static [&'static str],
    pub key_prefixes: &'static [&'static str],
    pub protocols: &'static [&'static str],
    pub table_title: &'static str,
    pub table_columns: [&'static str; 3],
    pub table_rows: &'static [[&'static str; 3]],
    pub console_link_label: Option<&'static str>,
    pub show_allowlist_in_summary: bool,
}

impl SimpleProviderSpec {
    pub fn providers_payload(&self) -> Value {
        let mut desc = ProviderDescriptor::new(
            self.id,
            self.display_name,
            self.id,
            self.protocols,
            &["api_key"],
            self.quota_supported,
        )
        .brand_label(self.brand_label)
        .short_label(self.short_label)
        .aliases(self.aliases)
        .default_base_url(self.api_base)
        .console_url(self.console_url)
        .auth_methods(&[AuthMethodSpec::api_key()]);
        if self.aggregator {
            desc = desc.aggregator(true);
        }
        if let Some(region) = self.region {
            desc = desc.region(region);
        }
        if !self.key_prefixes.is_empty() {
            desc = desc.key_prefixes(self.key_prefixes);
        }
        Value::Array(vec![desc.into_value()])
    }

    pub fn describe(&self, settings_val: Option<&Value>) -> Value {
        let mut section_children = vec![json!({
            "type": "table",
            "columns": self.table_columns,
            "rows": self.table_rows,
        })];
        if let Some(link_label) = self.console_link_label {
            section_children.push(json!({
                "type": "form",
                "children": [{
                    "type": "link",
                    "label": link_label,
                    "url": self.console_url,
                }]
            }));
        }
        let summary = if self.show_allowlist_in_summary {
            let count = settings_val
                .and_then(super::parse_simple_allowlist)
                .map_or(0, |l| l.len());
            if count == 0 {
                format!("{} 已就绪 · 全部模型", self.display_name)
            } else {
                format!("{} 已就绪 · 白名单 {count} 个", self.display_name)
            }
        } else {
            self.status_summary.to_string()
        };
        let mut items = vec![json!({
            "label": "上游域名",
            "value": self.api_host,
            "tone": "ok",
            "mono": true,
        })];
        if let Some(formats) = self.status_formats {
            items.push(json!({
                "label": "支持格式",
                "value": formats,
                "tone": "neutral",
                "mono": false,
            }));
        }
        items.push(json!({
            "label": "密钥标识",
            "value": format!("{}/{}", self.plugin_id, self.id),
            "tone": "neutral",
            "mono": true,
        }));
        json!({
            "layout": "form_settings",
            "nodes": [
                {
                    "type": "section",
                    "title": self.table_title,
                    "children": section_children,
                }
            ],
            "config_schema": {
                "title": format!("{} 密钥与选项", self.brand_label),
                "description": format!("配置你的 {} API 密钥（加密保存在本机密钥库中）。", self.display_name),
                "module": "default",
                "fields": [
                    {
                        "key": "api_key",
                        "label": self.key_label,
                        "description": self.key_description,
                        "group": "密钥配置",
                        "kind": { "type": "secret", "pool": self.id },
                        "placeholder": self.key_placeholder,
                    },
                    {
                        "key": "models",
                        "label": "模型白名单",
                        "description": self.allowlist_description,
                        "group": self.allowlist_group,
                        "kind": { "type": "string_list" },
                        "advanced": true,
                    }
                ]
            },
            "actions": [
                {
                    "id": "test_connection",
                    "label": "测试连接",
                    "description": self.test_description,
                    "style": "default",
                }
            ],
            "status": {
                "summary": summary,
                "tone": "ok",
                "items": items,
                "notices": [],
            }
        })
    }
}
