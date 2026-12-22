//! ZenMux 供应商 Slug 与模型 ID 解析（`model_slug:provider_slug`）。

use serde_json::Value;
use zenpie_plugin::PluginError;

use crate::catalog::is_model_id;

pub fn is_provider_slug(value: &str) -> bool {
    let bytes = value.as_bytes();
    !bytes.is_empty()
        && value != "."
        && value != ".."
        && bytes.len() <= 64
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// 解析后的模型 ID。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelSpec {
    /// 完整模型 ID（含可选 `:provider_slug`）。
    pub id: String,
    /// 不含供应商后缀的 `vendor/model`。
    pub base_id: String,
    /// 可选的供应商 Slug。
    pub provider_slug: Option<String>,
}

impl ModelSpec {
    /// 解析模型 ID：`vendor/model`，可选后缀 `:provider_slug`。
    pub fn parse(raw: &str) -> Result<Self, PluginError> {
        let trimmed = raw.trim();
        if trimmed.contains(char::is_whitespace) {
            return Err(PluginError::invalid_input(format!(
                "模型 ID `{trimmed}` 不能包含空白"
            )));
        }
        let (base, slug) = match trimmed.split_once(':') {
            Some((base, provider)) => {
                if !is_provider_slug(provider) {
                    return Err(PluginError::invalid_input(format!(
                        "供应商 Slug `{provider}` 不合法（仅支持字母、数字、`-`、`_`、`.`）"
                    )));
                }
                (base, Some(provider.to_string()))
            }
            None => (trimmed, None),
        };
        if !is_model_id(base) {
            return Err(PluginError::invalid_input(format!(
                "模型 ID `{base}` 必须为 `vendor/model` 格式"
            )));
        }
        Ok(Self {
            id: match &slug {
                Some(provider) => format!("{base}:{provider}"),
                None => base.to_string(),
            },
            base_id: base.to_string(),
            provider_slug: slug,
        })
    }

    /// 合并单独输入的供应商 Slug；已带后缀且冲突时报错。
    pub fn with_provider_slug(mut self, slug: Option<&str>) -> Result<Self, PluginError> {
        let Some(raw) = slug.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(self);
        };
        if !is_provider_slug(raw) {
            return Err(PluginError::invalid_input(format!(
                "供应商 Slug `{raw}` 不合法（仅支持字母、数字、`-`、`_`、`.`）"
            )));
        }
        match &self.provider_slug {
            Some(existing) if existing == raw => Ok(self),
            Some(existing) => Err(PluginError::invalid_input(format!(
                "模型 ID 已指定供应商 `{existing}`，与输入 `{raw}` 不一致"
            ))),
            None => {
                self.provider_slug = Some(raw.to_string());
                self.id = format!("{}:{raw}", self.base_id);
                Ok(self)
            }
        }
    }
}

/// 从设置中的 `custom_models` 解析手动添加的模型列表（支持字符串或字符串数组）。
pub fn parse_custom_models(settings: &Value, section: &str) -> Result<Vec<ModelSpec>, PluginError> {
    let mut raw_entries: Vec<String> = Vec::new();
    let mut collect = |value: Option<&Value>| match value {
        Some(Value::String(s)) => {
            for part in s.split([',', '\n', '\r', ';']) {
                let trimmed = part.trim();
                if !trimmed.is_empty() {
                    raw_entries.push(trimmed.to_string());
                }
            }
        }
        Some(Value::Array(arr)) => {
            for item in arr {
                if let Some(s) = item.as_str() {
                    let trimmed = s.trim();
                    if !trimmed.is_empty() {
                        raw_entries.push(trimmed.to_string());
                    }
                }
            }
        }
        _ => {}
    };
    collect(settings.get("custom_models"));
    if let Some(section) = settings.get(section).and_then(Value::as_object) {
        collect(section.get("custom_models"));
    }
    let mut out = Vec::new();
    for entry in raw_entries {
        let spec = ModelSpec::parse(&entry)?;
        if !out.contains(&spec) {
            out.push(spec);
        }
    }
    Ok(out)
}
