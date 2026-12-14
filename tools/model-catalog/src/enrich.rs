//! 模型目录批量富化引擎（`model-catalog-enrich`）：应用 `models.dev` 索引、离线矩阵、上限钳制与能力标签分类。

use std::collections::HashMap;

use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;

use crate::catalog::{
    CatalogIo, IndexedCatalog, load_catalog, lookup_catalog_metadata, lookup_reasoning_entry,
};
use crate::keys::{is_catalog_aggregator, resolve_lookup_keys};
use crate::matrix::{
    OfflineReasoningProfile, cap_map_bool, classify_supports_image_gen,
    classify_supports_reasoning_flag, classify_supports_video_gen, classify_supports_vision,
    classify_supports_web_search, derive_protocols_from_supported_apis, is_canonical_effort,
    is_dated_snapshot, is_hard_non_canonical_variant, is_legacy_generation, is_media_only_model,
    is_non_chat_model, is_pure_passthrough_protocols, model_generation_key, normalize_effort_list,
    offline_reasoning_profile,
};
use crate::parser::{ModelLimit, ModelPricing, ModelsDevMatch};

fn capabilities_has_reasoning(capabilities: &Option<Value>) -> bool {
    capabilities
        .as_ref()
        .and_then(|c| c.get("reasoning"))
        .and_then(Value::as_bool)
        == Some(true)
}

fn capabilities_disables_reasoning(capabilities: &Option<Value>) -> bool {
    capabilities
        .as_ref()
        .and_then(|c| c.get("reasoning"))
        .and_then(Value::as_bool)
        == Some(false)
}

fn ensure_capabilities_reasoning(capabilities: &mut Option<Value>, enabled: bool) {
    match capabilities {
        Some(Value::Object(map)) => {
            map.insert("reasoning".to_string(), Value::Bool(enabled));
        }
        None if enabled => {
            *capabilities = Some(json!({"reasoning": true}));
        }
        _ => {}
    }
}

fn extract_modalities_from_caps(caps: Option<&Value>) -> (Vec<String>, Vec<String>) {
    let mut input = Vec::new();
    let mut output = Vec::new();
    let push_uniq = |list: &mut Vec<String>, s: &str| {
        let low = s.trim().to_ascii_lowercase();
        if !low.is_empty() && !list.contains(&low) {
            list.push(low);
        }
    };
    let Some(obj) = caps.and_then(Value::as_object) else {
        return (input, output);
    };
    if let Some(arr) = obj.get("input_modalities").and_then(Value::as_array) {
        for v in arr.iter().filter_map(Value::as_str) {
            push_uniq(&mut input, v);
        }
    }
    match obj.get("input") {
        Some(Value::Array(arr)) => {
            for v in arr.iter().filter_map(Value::as_str) {
                push_uniq(&mut input, v);
            }
        }
        Some(Value::Object(map)) => {
            for (k, v) in map {
                if v.as_bool() == Some(true) {
                    push_uniq(&mut input, k);
                }
            }
        }
        _ => {}
    }
    if let Some(arr) = obj.get("output_modalities").and_then(Value::as_array) {
        for v in arr.iter().filter_map(Value::as_str) {
            push_uniq(&mut output, v);
        }
    }
    match obj.get("output") {
        Some(Value::Array(arr)) => {
            for v in arr.iter().filter_map(Value::as_str) {
                push_uniq(&mut output, v);
            }
        }
        Some(Value::Object(map)) => {
            for (k, v) in map {
                if v.as_bool() == Some(true) {
                    push_uniq(&mut output, k);
                }
            }
        }
        _ => {}
    }
    (input, output)
}

fn string_vec(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn clamp_limit_values(context: Option<u64>, output: Option<u64>) -> Option<ModelLimit> {
    let ctx = context.filter(|&v| v > 0);
    let mut out = output.filter(|&v| v > 0);
    if let (Some(c), Some(o)) = (ctx, out)
        && o > c
    {
        out = Some(c);
    }
    (ctx.is_some() || out.is_some()).then_some(ModelLimit {
        context: ctx,
        output: out,
    })
}

fn reconcile_effective_protocols(
    protocols: &[String],
    supported_apis: &[String],
    default_protocols: &[String],
) -> Vec<String> {
    let derived = derive_protocols_from_supported_apis(supported_apis);
    if !derived.is_empty() && is_pure_passthrough_protocols(&derived) {
        return derived;
    }
    let mut out = if protocols.is_empty() {
        if !default_protocols.is_empty() {
            default_protocols.to_vec()
        } else {
            vec!["openai".to_string()]
        }
    } else {
        protocols.to_vec()
    };
    for dp in derived {
        if !out.iter().any(|existing| {
            let low = existing.trim().to_ascii_lowercase();
            low == dp || (dp == "openai_chat" && low == "openai")
        }) {
            out.push(dp);
        }
    }
    out
}

struct EnrichedCandidate {
    out: Value,
    eligible_for_recommendation: bool,
    generation: Option<(String, Vec<u32>, bool)>,
    is_secondary_unversioned: bool,
}

fn enrich_single_model(
    catalog: Option<&IndexedCatalog>,
    is_agg: bool,
    provider_id: &str,
    default_protocols: &[String],
    raw_model: &Value,
) -> Option<EnrichedCandidate> {
    let obj = raw_model.as_object()?;
    let id = obj
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;

    let protocols = string_vec(obj.get("protocols"));
    let supported_apis = string_vec(obj.get("supported_apis"));
    let eff_protocols =
        reconcile_effective_protocols(&protocols, &supported_apis, default_protocols);
    let pure_passthrough = is_pure_passthrough_protocols(&eff_protocols);

    let keys = resolve_lookup_keys(provider_id, id);
    let md_match = catalog
        .zip(keys.as_ref())
        .and_then(|(cat, k)| lookup_reasoning_entry(cat, provider_id, k));
    let md_meta = catalog
        .zip(keys.as_ref())
        .and_then(|(cat, k)| lookup_catalog_metadata(cat, provider_id, k));

    let raw_limit = obj.get("limit").and_then(Value::as_object);
    let mut ctx = raw_limit
        .and_then(|l| l.get("context"))
        .and_then(Value::as_u64)
        .filter(|&v| v > 0);
    let mut out = raw_limit
        .and_then(|l| l.get("output"))
        .and_then(Value::as_u64)
        .filter(|&v| v > 0);
    if (ctx.is_none() || out.is_none())
        && let Some(md_lim) = md_meta.as_ref().and_then(|m| m.limit.as_ref())
    {
        if ctx.is_none() {
            ctx = md_lim.context.filter(|&v| v > 0);
        }
        if out.is_none() {
            out = md_lim.output.filter(|&v| v > 0);
        }
    }
    let final_limit = clamp_limit_values(ctx, out);

    let mut capabilities = obj.get("capabilities").filter(|v| v.is_object()).cloned();
    let existing_raw_efforts = string_vec(
        obj.get("reasoning_efforts")
            .or_else(|| obj.get("efforts"))
            .or_else(|| {
                capabilities
                    .as_ref()
                    .and_then(|c| c.get("reasoning_efforts"))
            }),
    );
    let existing_efforts = normalize_effort_list(&existing_raw_efforts);
    let is_generic_fallback = existing_efforts.len() == 3
        && existing_efforts[0] == "low"
        && existing_efforts[1] == "medium"
        && existing_efforts[2] == "high";

    let mut catalog_source = "none";
    let (reasoning_efforts, mut default_reasoning_effort) = if pure_passthrough {
        (Vec::new(), None)
    } else {
        let mut efforts = existing_efforts.clone();
        if let Some(m) = &md_match {
            catalog_source = "models.dev";
            match m {
                ModelsDevMatch::Reasoning { efforts: md_eff } => {
                    ensure_capabilities_reasoning(&mut capabilities, true);
                    if existing_efforts.is_empty()
                        || is_agg
                        || (is_generic_fallback && !md_eff.is_empty())
                    {
                        efforts = md_eff.clone();
                    }
                }
                ModelsDevMatch::Disabled => {
                    if is_agg
                        || capabilities_disables_reasoning(&capabilities)
                        || existing_efforts.is_empty()
                    {
                        efforts.clear();
                    }
                }
            }
        } else if capabilities_disables_reasoning(&capabilities) {
            if is_agg
                && let Some(OfflineReasoningProfile::Reasoning(off_eff)) =
                    offline_reasoning_profile(id)
            {
                catalog_source = "offline_matrix";
                ensure_capabilities_reasoning(&mut capabilities, true);
                efforts = off_eff;
            } else {
                efforts.clear();
            }
        } else if existing_efforts.is_empty() || is_agg || is_generic_fallback {
            match offline_reasoning_profile(id) {
                Some(OfflineReasoningProfile::Reasoning(off_eff)) => {
                    catalog_source = "offline_matrix";
                    ensure_capabilities_reasoning(&mut capabilities, true);
                    if existing_efforts.is_empty() || is_agg || !off_eff.is_empty() {
                        efforts = off_eff;
                    }
                }
                Some(OfflineReasoningProfile::NonReasoning) => {
                    catalog_source = "offline_matrix";
                    if existing_efforts.is_empty() || is_agg {
                        efforts.clear();
                    }
                }
                None => {
                    if existing_efforts.is_empty() {
                        if capabilities_has_reasoning(&capabilities) {
                            efforts = vec!["low".into(), "medium".into(), "high".into()];
                            catalog_source = "provider";
                        } else {
                            efforts.clear();
                        }
                    } else {
                        catalog_source = "provider";
                    }
                }
            }
        } else {
            catalog_source = "provider";
        }
        let def_eff = if efforts.is_empty() {
            None
        } else {
            obj.get("default_reasoning_effort")
                .or_else(|| obj.get("default_effort"))
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty() && s != "default" && is_canonical_effort(s))
        };
        (efforts, def_eff)
    };
    if reasoning_efforts.is_empty() {
        default_reasoning_effort = None;
    }
    if catalog_source == "none" && md_meta.is_some() {
        catalog_source = "models.dev";
    }

    let (mut input_mods, mut output_mods) = extract_modalities_from_caps(capabilities.as_ref());
    if let Some(md_mods) = md_meta.as_ref().and_then(|m| m.modalities.as_ref()) {
        if input_mods.is_empty() {
            input_mods = md_mods.input.clone();
        }
        if output_mods.is_empty() {
            output_mods = md_mods.output.clone();
        }
    }

    let media_only = is_media_only_model(&eff_protocols, &supported_apis, &output_mods);
    let supports_reasoning = classify_supports_reasoning_flag(
        id,
        pure_passthrough,
        &reasoning_efforts,
        capabilities.as_ref(),
    );
    let supports_image_gen = classify_supports_image_gen(
        capabilities.as_ref(),
        &eff_protocols,
        &supported_apis,
        &output_mods,
    );
    let supports_video_gen = classify_supports_video_gen(
        capabilities.as_ref(),
        &eff_protocols,
        &supported_apis,
        &output_mods,
    );
    let supports_vision =
        classify_supports_vision(id, capabilities.as_ref(), &input_mods, media_only);
    let supports_web_search =
        classify_supports_web_search(id, capabilities.as_ref(), obj.get("web_search"));
    let dated_snapshot = is_dated_snapshot(id);
    let non_chat = is_non_chat_model(id, &eff_protocols, &supported_apis, &output_mods);
    let eligible_for_recommendation = !non_chat
        && !dated_snapshot
        && !is_legacy_generation(id)
        && !is_hard_non_canonical_variant(id);
    let generation = model_generation_key(id);
    let is_secondary_unversioned = id.trim().to_ascii_lowercase().ends_with("-preview")
        || id.trim().to_ascii_lowercase().ends_with(":free");

    let pricing = obj
        .get("pricing")
        .or_else(|| obj.get("cost"))
        .and_then(ModelPricing::from_json)
        .or_else(|| {
            capabilities
                .as_ref()
                .and_then(|c| c.get("pricing").or_else(|| c.get("cost")))
                .and_then(ModelPricing::from_json)
        })
        .or_else(|| md_meta.as_ref().and_then(|m| m.pricing.clone()));

    let release_date = obj
        .get("release_date")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            capabilities
                .as_ref()
                .and_then(|c| c.get("release_date"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .or_else(|| md_meta.as_ref().and_then(|m| m.release_date.clone()));

    let mut cap_map = match capabilities {
        Some(Value::Object(m)) => m,
        _ => Map::new(),
    };
    if !cap_map.contains_key("reasoning") && supports_reasoning {
        cap_map.insert("reasoning".into(), Value::Bool(true));
    }
    if cap_map_bool(&cap_map, &["vision"]).is_none() {
        cap_map.insert("vision".into(), Value::Bool(supports_vision));
    }
    if cap_map_bool(&cap_map, &["image_generation", "image_gen"]).is_none() && supports_image_gen {
        cap_map.insert("image_generation".into(), Value::Bool(true));
    }
    if cap_map_bool(&cap_map, &["video_generation", "video_gen"]).is_none() && supports_video_gen {
        cap_map.insert("video_generation".into(), Value::Bool(true));
    }
    if cap_map_bool(&cap_map, &["web_search", "search", "grounding"]).is_none()
        && supports_web_search
    {
        cap_map.insert("web_search".into(), Value::Bool(true));
    }
    if !input_mods.is_empty() && !cap_map.contains_key("input_modalities") {
        cap_map.insert("input_modalities".into(), json!(input_mods));
    }
    if !output_mods.is_empty() && !cap_map.contains_key("output_modalities") {
        cap_map.insert("output_modalities".into(), json!(output_mods));
    }
    if let Some(tc) = md_meta.as_ref().and_then(|m| m.tool_call)
        && !cap_map.contains_key("tool_call")
    {
        cap_map.insert("tool_call".into(), Value::Bool(tc));
    }
    if let Some(att) = md_meta.as_ref().and_then(|m| m.attachment)
        && !cap_map.contains_key("attachment")
    {
        cap_map.insert("attachment".into(), Value::Bool(att));
    }
    if let Some(ref p) = pricing
        && !cap_map.contains_key("pricing")
    {
        cap_map.insert("pricing".into(), p.to_json());
    }
    if let Some(ref rd) = release_date
        && !cap_map.contains_key("release_date")
    {
        cap_map.insert("release_date".into(), json!(rd));
    }
    cap_map.insert("recommended".into(), Value::Bool(false));
    cap_map.insert("dated_snapshot".into(), Value::Bool(dated_snapshot));

    let mut out_obj = Map::new();
    out_obj.insert("id".into(), json!(id));
    if let Some(lim) = final_limit {
        let mut lobj = Map::new();
        if let Some(c) = lim.context {
            lobj.insert("context".into(), json!(c));
        }
        if let Some(o) = lim.output {
            lobj.insert("output".into(), json!(o));
        }
        out_obj.insert("limit".into(), Value::Object(lobj));
    }
    out_obj.insert("reasoning_efforts".into(), json!(reasoning_efforts));
    if let Some(def) = default_reasoning_effort {
        out_obj.insert("default_reasoning_effort".into(), json!(def));
    }
    if !input_mods.is_empty() || !output_mods.is_empty() {
        out_obj.insert(
            "modalities".into(),
            json!({
                "input": input_mods,
                "output": output_mods,
            }),
        );
    }
    if let Some(p) = pricing {
        out_obj.insert("pricing".into(), p.to_json());
    }
    if let Some(rd) = release_date {
        out_obj.insert("release_date".into(), json!(rd));
    }
    out_obj.insert("capabilities".into(), Value::Object(cap_map));
    out_obj.insert("supports_reasoning".into(), Value::Bool(supports_reasoning));
    out_obj.insert("supports_vision".into(), Value::Bool(supports_vision));
    out_obj.insert("supports_image_gen".into(), Value::Bool(supports_image_gen));
    out_obj.insert("supports_video_gen".into(), Value::Bool(supports_video_gen));
    out_obj.insert(
        "supports_web_search".into(),
        Value::Bool(supports_web_search),
    );
    out_obj.insert("dated_snapshot".into(), Value::Bool(dated_snapshot));
    out_obj.insert("recommended".into(), Value::Bool(false));
    out_obj.insert("catalog_source".into(), json!(catalog_source));

    Some(EnrichedCandidate {
        out: Value::Object(out_obj),
        eligible_for_recommendation,
        generation,
        is_secondary_unversioned,
    })
}

/// 批量富化模型列表（`model-catalog-enrich`，内部加载并构建索引）。
pub fn enrich_catalog(io: &dyn CatalogIo, call: &Value) -> Result<Value, PluginError> {
    let indexed = load_catalog(io).map(IndexedCatalog::new);
    enrich_catalog_with_index(indexed.as_ref(), call)
}

/// 复用已加载的 [`IndexedCatalog`] 执行批量富化（供 Wasm 线程本地缓存热路径调用）。
pub fn enrich_catalog_with_index(
    indexed: Option<&IndexedCatalog>,
    call: &Value,
) -> Result<Value, PluginError> {
    let catalog_populated = indexed.is_some_and(|c| !c.is_empty());

    let requests: Vec<&Value> = if let Some(arr) = call.get("requests").and_then(Value::as_array) {
        arr.iter().collect()
    } else if call.get("models").is_some() {
        vec![call]
    } else {
        return Err(PluginError::invalid_input(
            "model-catalog-enrich 缺少 requests 数组或 models 字段",
        ));
    };

    let mut results = Vec::with_capacity(requests.len());
    for req in requests {
        let plugin_id = req
            .get("plugin_id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let provider_id = req
            .get("provider_id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let is_agg = req
            .get("is_aggregator")
            .and_then(Value::as_bool)
            .unwrap_or_else(|| is_catalog_aggregator(plugin_id, provider_id));
        let default_protocols = string_vec(req.get("default_protocols"));

        // 第一遍：富化每个模型，并收集每个模型家族的最高版本与规范性等级。
        let mut candidates: Vec<EnrichedCandidate> = req
            .get("models")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|m| {
                        enrich_single_model(indexed, is_agg, provider_id, &default_protocols, m)
                    })
                    .collect()
            })
            .unwrap_or_default();

        let mut best_by_family: HashMap<String, (Vec<u32>, bool)> = HashMap::new();
        for cand in &candidates {
            if !cand.eligible_for_recommendation {
                continue;
            }
            if let Some((ref fam, ref ver, is_secondary)) = cand.generation {
                let rank = (ver.clone(), !is_secondary);
                best_by_family
                    .entry(fam.clone())
                    .and_modify(|cur| {
                        if rank > *cur {
                            *cur = rank.clone();
                        }
                    })
                    .or_insert(rank);
            }
        }

        // 第二遍：严格仅对每个家族最新代的规范正式模型标记 `recommended = true`。
        let mut models = Vec::with_capacity(candidates.len());
        for cand in &mut candidates {
            let recommended = if !cand.eligible_for_recommendation {
                false
            } else if let Some((ref fam, ref ver, is_secondary)) = cand.generation {
                best_by_family
                    .get(fam.as_str())
                    .is_some_and(|(best_ver, best_canon)| {
                        ver == best_ver && (!is_secondary) == *best_canon
                    })
            } else {
                !cand.is_secondary_unversioned
            };
            if let Some(obj) = cand.out.as_object_mut() {
                obj.insert("recommended".into(), Value::Bool(recommended));
                if let Some(cap) = obj.get_mut("capabilities").and_then(Value::as_object_mut) {
                    cap.insert("recommended".into(), Value::Bool(recommended));
                }
            }
            models.push(std::mem::take(&mut cand.out));
        }

        results.push(json!({
            "plugin_id": plugin_id,
            "provider_id": provider_id,
            "models": models,
        }));
    }

    Ok(json!({
        "source": "models.dev",
        "catalog_populated": catalog_populated,
        "results": results,
    }))
}
