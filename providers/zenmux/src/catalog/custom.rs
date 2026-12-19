use super::*;

pub(super) fn build_custom_entry(
    spec: &ModelSpec,
    base: Option<&Value>,
    provider_name: Option<&str>,
) -> Value {
    let label = spec
        .provider_slug
        .as_deref()
        .map(|slug| provider_name.unwrap_or(slug));
    if let Some(base) = base {
        let mut entry = base.clone();
        entry["id"] = json!(spec.id);
        let display = base
            .get("display_name")
            .and_then(Value::as_str)
            .unwrap_or(&spec.base_id)
            .to_string();
        entry["display_name"] = json!(match label {
            Some(provider) => format!("{display} · {provider}"),
            None => display,
        });
        return entry;
    }
    let preferred = family_preferred_api(&spec.base_id);
    let preferred_proto = api_to_protocol(preferred).unwrap_or("openai");
    let protocols: Vec<&str> = if preferred_proto == "openai_responses" {
        vec!["openai", "openai_responses"]
    } else {
        vec![preferred_proto]
    };
    let mut display = spec.base_id.clone();
    if let Some(provider) = label {
        display = format!("{display} · {provider}");
    }
    let mut merged = Map::new();
    merged.insert("id".into(), json!(spec.id));
    merged.insert("display_name".into(), json!(display));
    merged.insert("preferred_api".into(), json!(preferred));
    merged.insert("preferred_protocol".into(), json!(preferred_proto));
    merged.insert("supported_apis".into(), json!([preferred]));
    merged.insert("protocols".into(), json!(protocols));
    merged.insert(
        "limit".into(),
        json!({"context": DEFAULT_CONTEXT_LIMIT, "output": DEFAULT_OUTPUT_LIMIT}),
    );
    let mut caps = Map::new();
    caps.insert(
        "reasoning".into(),
        json!(is_known_reasoning_model_override(&spec.base_id)),
    );
    caps.insert("tool_call".into(), json!(true));
    caps.insert("attachment".into(), json!(false));
    let mut input_map = Map::new();
    for &modality in INPUT_MODALITIES {
        input_map.insert(modality.into(), json!(modality == "text"));
    }
    caps.insert("input".into(), Value::Object(input_map));
    write_output_modalities(&mut merged, &mut caps, true, false, false);
    merged.insert("capabilities".into(), Value::Object(caps));
    Value::Object(merged)
}
