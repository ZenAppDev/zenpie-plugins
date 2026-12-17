//! 手动模型与供应商 Slug 的可用性检查（仅查询公开目录，不消耗推理额度）。

use std::collections::BTreeMap;

use serde_json::{Value, json};
use zenpie_plugin::PluginError;

use crate::slug::{ModelSpec, is_provider_slug};

fn model_ids(body: Option<&Value>) -> Vec<&str> {
    body.and_then(|v| v.get("data"))
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.get("id").or_else(|| item.get("slug"))?.as_str())
                .collect()
        })
        .unwrap_or_default()
}

fn providers_of(details_body: Option<&Value>, base_id: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let Some(items) = details_body
        .and_then(|v| v.get("data"))
        .and_then(Value::as_array)
    else {
        return out;
    };
    for item in items {
        if item.get("slug").and_then(Value::as_str) != Some(base_id) {
            continue;
        }
        for ep in item
            .get("endpoints")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let Some(slug) = ep
                .get("provider_slug")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| is_provider_slug(s))
            else {
                continue;
            };
            let name = ep
                .get("provider")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(slug)
                .to_string();
            out.entry(slug.to_string()).or_insert(name);
        }
    }
    out
}

/// 校验 `spec` 是否在 ZenMux 目录中，且（若指定）供应商 Slug 是否在模型供应商列表中。
pub fn test_model_in_catalog(
    spec: &ModelSpec,
    models_body: &Value,
    details_body: Option<&Value>,
) -> Result<Value, PluginError> {
    let found_in_models = model_ids(Some(models_body))
        .iter()
        .any(|id| *id == spec.base_id);
    let found_in_details = model_ids(details_body).iter().any(|id| *id == spec.base_id);
    if !found_in_models && !found_in_details {
        return Err(PluginError::invalid_input(format!(
            "模型 `{}` 不在 ZenMux 当前模型列表中（请确认 `vendor/model` 格式或稍后重试）",
            spec.base_id
        )));
    }
    let providers = providers_of(details_body, &spec.base_id);
    let available: Vec<Value> = providers
        .iter()
        .map(|(slug, name)| json!({"slug": slug, "name": name}))
        .collect();
    let available_text = if providers.is_empty() {
        String::new()
    } else {
        providers
            .iter()
            .map(|(slug, name)| format!("{name}（{slug}）"))
            .collect::<Vec<_>>()
            .join("、")
    };
    let mut out = json!({
        "ok": true,
        "model_id": spec.id,
        "base_model": spec.base_id,
        "provider_slug": spec.provider_slug,
        "available_providers": available,
    });
    match spec.provider_slug.as_deref() {
        None => {
            let message = if available_text.is_empty() {
                format!(
                    "模型 {} 可用；未指定供应商 Slug，默认按原厂路由。",
                    spec.base_id
                )
            } else {
                format!(
                    "模型 {} 可用；未指定供应商 Slug，默认按原厂路由。可用供应商：{available_text}",
                    spec.base_id
                )
            };
            out["provider_listed"] = Value::Null;
            out["message"] = json!(message);
            Ok(out)
        }
        Some(slug) => {
            if providers.is_empty() {
                out["provider_listed"] = Value::Null;
                out["message"] = json!(format!(
                    "模型 {} 可用，但 ZenMux 未返回该模型的供应商列表，无法校验供应商 Slug `{slug}`；请求时会按 `{}` 直接传给 ZenMux。",
                    spec.base_id, spec.id
                ));
                return Ok(out);
            }
            let Some(name) = providers.get(slug) else {
                return Err(PluginError::invalid_input(format!(
                    "模型 {} 可用，但供应商 Slug `{slug}` 不在 ZenMux 返回的供应商列表中（可用：{available_text}）",
                    spec.base_id
                )));
            };
            out["provider_listed"] = json!(true);
            out["provider_name"] = json!(name);
            out["message"] = json!(format!(
                "模型 {} 与供应商 {}（{slug}）均可用。",
                spec.base_id, name
            ));
            Ok(out)
        }
    }
}
