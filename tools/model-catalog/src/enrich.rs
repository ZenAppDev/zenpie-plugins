//! 模型目录批量富化引擎（`model-catalog-enrich`）：应用 `models.dev` 索引、离线矩阵、上限钳制与能力标签分类。

use std::cmp::Ordering;
use std::collections::HashMap;

use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;

use crate::catalog::{
    CatalogIo, IndexedCatalog, load_catalog, lookup_alias_sibling_pricing, lookup_catalog_metadata,
    lookup_exact_reasoning_entry, lookup_sibling_metadata, lookup_sibling_reasoning,
};
use crate::keys::{
    base_family_from_kin, cmp_version_tuple, is_catalog_aggregator, normalize_maker_catalog,
    resolve_lookup_keys, versionless_kin_and_version,
};
use crate::matrix::{
    OfflineReasoningProfile, cap_map_bool, classify_supports_image_gen,
    classify_supports_reasoning_flag, classify_supports_video_gen, classify_supports_vision,
    classify_supports_web_search, derive_protocols_from_supported_apis, is_canonical_effort,
    is_dated_snapshot, is_finetuned_id, is_hard_non_canonical_variant, is_legacy_generation,
    is_media_only_model, is_non_chat_model, is_non_chat_utility_id, is_pure_passthrough_protocols,
    model_generation_key, normalize_effort_list, offline_reasoning_profile,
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
    let collect = |list_key: &str, map_key: &str, dst: &mut Vec<String>| {
        if let Some(arr) = obj.get(list_key).and_then(Value::as_array) {
            for v in arr.iter().filter_map(Value::as_str) {
                push_uniq(dst, v);
            }
        }
        match obj.get(map_key) {
            Some(Value::Array(arr)) => {
                for v in arr.iter().filter_map(Value::as_str) {
                    push_uniq(dst, v);
                }
            }
            Some(Value::Object(map)) => {
                for (k, v) in map {
                    if v.as_bool() == Some(true) {
                        push_uniq(dst, k);
                    }
                }
            }
            _ => {}
        }
    };
    collect("input_modalities", "input", &mut input);
    collect("output_modalities", "output", &mut output);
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
    is_catalog_miss: bool,
    // 同批次兄弟启发式补齐所需的轻量元信息
    kin_ver: Option<(String, Vec<u32>)>,
    base_family: Option<String>,
    vendor_scope: Option<String>,
    non_chat: bool,
    legacy_gen: bool,
    known_non_reasoning: bool,
    direct_disabled_reasoning: bool,
    resolved_disabled_reasoning: bool,
    catalog_source: &'static str,
    reasoning_efforts: Vec<String>,
    default_reasoning_effort: Option<String>,
    limit: Option<ModelLimit>,
    pricing: Option<ModelPricing>,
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
    let bare = keys.as_ref().map(|k| k.bare.as_str()).unwrap_or_default();
    let utility_non_chat = is_non_chat_utility_id(bare);
    let legacy_gen = is_legacy_generation(id);

    let exact_md_match = catalog
        .zip(keys.as_ref())
        .and_then(|(cat, k)| lookup_exact_reasoning_entry(cat, provider_id, k));
    let exact_md_meta = catalog
        .zip(keys.as_ref())
        .and_then(|(cat, k)| lookup_catalog_metadata(cat, provider_id, k));
    let exact_catalog_hit = exact_md_match.is_some() || exact_md_meta.is_some();

    let mut capabilities = obj.get("capabilities").filter(|v| v.is_object()).cloned();
    let (mut input_mods, mut output_mods) = extract_modalities_from_caps(capabilities.as_ref());
    if let Some(md_mods) = exact_md_meta.as_ref().and_then(|m| m.modalities.as_ref()) {
        if input_mods.is_empty() {
            input_mods = md_mods.input.clone();
        }
        if output_mods.is_empty() {
            output_mods = md_mods.output.clone();
        }
    }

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
        && let Some(md_lim) = exact_md_meta.as_ref().and_then(|m| m.limit.as_ref())
    {
        if ctx.is_none() {
            ctx = md_lim.context.filter(|&v| v > 0);
        }
        if out.is_none() {
            out = md_lim.output.filter(|&v| v > 0);
        }
    }

    let pre_media_only = is_media_only_model(&eff_protocols, &supported_apis, &output_mods);
    let can_inherit_sibling = !pure_passthrough && !utility_non_chat && !pre_media_only;

    // 若精确目录缺失保守能力元数据（上下文/输出上限、模态、tool_call、attachment），回退同家族兄弟条目
    let need_sibling_meta = can_inherit_sibling
        && (ctx.is_none()
            || out.is_none()
            || input_mods.is_empty()
            || output_mods.is_empty()
            || exact_md_meta.as_ref().and_then(|m| m.tool_call).is_none()
            || exact_md_meta.as_ref().and_then(|m| m.attachment).is_none());
    let sibling_meta = if need_sibling_meta {
        catalog
            .zip(keys.as_ref())
            .and_then(|(cat, k)| lookup_sibling_metadata(cat, provider_id, k))
    } else {
        None
    };

    if let Some(sib_lim) = sibling_meta.as_ref().and_then(|m| m.limit.as_ref()) {
        if ctx.is_none() {
            ctx = sib_lim.context.filter(|&v| v > 0);
        }
        if out.is_none() {
            out = sib_lim.output.filter(|&v| v > 0);
        }
    }
    if let Some(sib_mods) = sibling_meta.as_ref().and_then(|m| m.modalities.as_ref()) {
        if input_mods.is_empty() {
            input_mods = sib_mods.input.clone();
        }
        if output_mods.is_empty() {
            output_mods = sib_mods.output.clone();
        }
    }
    let final_limit = clamp_limit_values(ctx, out);

    let media_only = is_media_only_model(&eff_protocols, &supported_apis, &output_mods);
    let non_chat = is_non_chat_model(id, &eff_protocols, &supported_apis, &output_mods);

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

    let offline_profile = offline_reasoning_profile(id);
    let known_non_reasoning =
        matches!(offline_profile, Some(OfflineReasoningProfile::NonReasoning));
    let raw_disables_reasoning = capabilities_disables_reasoning(&capabilities);
    let direct_disabled_reasoning = !is_agg && raw_disables_reasoning;

    let mut catalog_source = "none";
    let mut resolved_disabled_reasoning = false;
    let (reasoning_efforts, mut default_reasoning_effort) = if pure_passthrough
        || non_chat
        || utility_non_chat
    {
        (Vec::new(), None)
    } else {
        let mut efforts = existing_efforts.clone();
        if let Some(m) = &exact_md_match {
            catalog_source = "models.dev";
            match m {
                ModelsDevMatch::Reasoning { efforts: md_eff } => {
                    ensure_capabilities_reasoning(&mut capabilities, true);
                    if md_eff.is_empty() {
                        // `models.dev` 标注 `reasoning: true` 但尚未录入 `reasoning_options` 时，
                        // 若离线矩阵或同主版本兄弟有明确档位则补齐；固定无档位推理（如 R1 / MiMo）保持空向量。
                        match &offline_profile {
                            Some(OfflineReasoningProfile::Reasoning(off_eff))
                                if !off_eff.is_empty() =>
                            {
                                if existing_efforts.is_empty() || is_agg || is_generic_fallback {
                                    efforts = off_eff.clone();
                                }
                            }
                            Some(OfflineReasoningProfile::Reasoning(_)) => {
                                if existing_efforts.is_empty() || is_agg || is_generic_fallback {
                                    efforts.clear();
                                }
                            }
                            _ => {
                                let sib = if !legacy_gen {
                                    catalog.zip(keys.as_ref()).and_then(|(cat, k)| {
                                        lookup_sibling_reasoning(cat, provider_id, k, true)
                                    })
                                } else {
                                    None
                                };
                                if let Some(ModelsDevMatch::Reasoning { efforts: sib_eff }) = sib
                                    && !sib_eff.is_empty()
                                    && (existing_efforts.is_empty()
                                        || is_agg
                                        || is_generic_fallback)
                                {
                                    efforts = sib_eff;
                                } else if existing_efforts.is_empty() || is_agg {
                                    efforts.clear();
                                }
                            }
                        }
                    } else if existing_efforts.is_empty() || is_agg || is_generic_fallback {
                        efforts = md_eff.clone();
                    }
                }
                ModelsDevMatch::Disabled => {
                    if is_agg || raw_disables_reasoning || existing_efforts.is_empty() {
                        efforts.clear();
                        resolved_disabled_reasoning = true;
                    }
                }
            }
        } else if direct_disabled_reasoning {
            efforts.clear();
        } else if known_non_reasoning {
            catalog_source = "offline_matrix";
            if existing_efforts.is_empty() || is_agg || raw_disables_reasoning {
                efforts.clear();
            }
        } else if existing_efforts.is_empty()
            || is_agg
            || is_generic_fallback
            || raw_disables_reasoning
        {
            // 优先顺序：同主版本目录兄弟 -> 离线家族矩阵 -> 跨主版本目录兄弟 -> 供应商原生声明
            let same_major_sib = if !legacy_gen {
                catalog
                    .zip(keys.as_ref())
                    .and_then(|(cat, k)| lookup_sibling_reasoning(cat, provider_id, k, true))
            } else {
                None
            };
            if let Some(ModelsDevMatch::Reasoning { efforts: sib_eff }) = &same_major_sib
                && !sib_eff.is_empty()
            {
                catalog_source = "models.dev_family";
                ensure_capabilities_reasoning(&mut capabilities, true);
                efforts = sib_eff.clone();
            } else if let Some(OfflineReasoningProfile::Reasoning(off_eff)) = offline_profile {
                catalog_source = "offline_matrix";
                ensure_capabilities_reasoning(&mut capabilities, true);
                if existing_efforts.is_empty() || is_agg || !off_eff.is_empty() {
                    efforts = off_eff;
                }
            } else if matches!(same_major_sib, Some(ModelsDevMatch::Disabled)) {
                // 最近同主版本兄弟显式禁用推理：阻断跨主版本或同批次老版本回退，防假阳性
                catalog_source = "models.dev_family";
                resolved_disabled_reasoning = true;
                if existing_efforts.is_empty() || is_agg || raw_disables_reasoning {
                    efforts.clear();
                }
            } else {
                let cross_major_sib = if !legacy_gen {
                    catalog
                        .zip(keys.as_ref())
                        .and_then(|(cat, k)| lookup_sibling_reasoning(cat, provider_id, k, false))
                } else {
                    None
                };
                if let Some(ModelsDevMatch::Reasoning { efforts: sib_eff }) = &cross_major_sib
                    && !sib_eff.is_empty()
                {
                    catalog_source = "models.dev_family";
                    ensure_capabilities_reasoning(&mut capabilities, true);
                    efforts = sib_eff.clone();
                } else if matches!(cross_major_sib, Some(ModelsDevMatch::Disabled)) {
                    catalog_source = "models.dev_family";
                    resolved_disabled_reasoning = true;
                    if existing_efforts.is_empty() || is_agg || raw_disables_reasoning {
                        efforts.clear();
                    }
                } else if raw_disables_reasoning {
                    efforts.clear();
                } else if existing_efforts.is_empty() {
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
    if catalog_source == "none" {
        if exact_md_meta.is_some() {
            catalog_source = "models.dev";
        } else if sibling_meta.is_some() {
            catalog_source = "models.dev_family";
        }
    }

    let supports_reasoning = if non_chat || utility_non_chat {
        false
    } else {
        classify_supports_reasoning_flag(
            id,
            pure_passthrough,
            &reasoning_efforts,
            capabilities.as_ref(),
        )
    };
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
    let eligible_for_recommendation =
        !non_chat && !dated_snapshot && !legacy_gen && !is_hard_non_canonical_variant(id);
    let generation = model_generation_key(id);
    let is_secondary_unversioned = id.trim().to_ascii_lowercase().ends_with("-preview")
        || id.trim().to_ascii_lowercase().ends_with(":free");
    let is_catalog_miss = !exact_catalog_hit
        && !pure_passthrough
        && !non_chat
        && !utility_non_chat
        && !legacy_gen
        && !is_finetuned_id(bare);

    let provider_pricing = obj
        .get("pricing")
        .or_else(|| obj.get("cost"))
        .and_then(ModelPricing::from_json)
        .or_else(|| {
            capabilities
                .as_ref()
                .and_then(|c| c.get("pricing").or_else(|| c.get("cost")))
                .and_then(ModelPricing::from_json)
        });
    let catalog_pricing = exact_md_meta
        .as_ref()
        .and_then(|m| m.pricing.clone())
        .or_else(|| {
            catalog
                .zip(keys.as_ref())
                .and_then(|(cat, k)| lookup_alias_sibling_pricing(cat, provider_id, k))
        });
    let has_provider_pricing = provider_pricing.is_some();
    let pricing = match (provider_pricing, catalog_pricing) {
        (Some(mut prov), Some(cat)) => {
            if prov.source.is_none() {
                prov.source = Some("provider".into());
            }
            prov.merge_missing(&cat);
            Some(prov)
        }
        (Some(mut prov), None) => {
            if prov.source.is_none() {
                prov.source = Some("provider".into());
            }
            Some(prov)
        }
        (None, Some(mut cat)) => {
            if cat.source.is_none() {
                cat.source = Some("catalog".into());
            }
            Some(cat)
        }
        (None, None) => None,
    };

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
        .or_else(|| exact_md_meta.as_ref().and_then(|m| m.release_date.clone()));

    let mut cap_map = match capabilities {
        Some(Value::Object(m)) => m,
        _ => Map::new(),
    };
    // 名称与供应商原名分开，重新富化时可替换旧目录名，且不把它当成供应商自定义名。
    if let Some((cat, keys)) = catalog.zip(keys.as_ref()) {
        if let Some(name) = cat.names.lookup(provider_id, keys) {
            cap_map.insert("catalog_name".into(), json!(name));
        } else if cap_map.contains_key("catalog_name") {
            cap_map.insert("catalog_name".into(), Value::Null);
        }
    }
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
    let resolved_tool_call = exact_md_meta
        .as_ref()
        .and_then(|m| m.tool_call)
        .or_else(|| sibling_meta.as_ref().and_then(|m| m.tool_call));
    if let Some(tc) = resolved_tool_call
        && !cap_map.contains_key("tool_call")
    {
        cap_map.insert("tool_call".into(), Value::Bool(tc));
    }
    let resolved_attachment = exact_md_meta
        .as_ref()
        .and_then(|m| m.attachment)
        .or_else(|| sibling_meta.as_ref().and_then(|m| m.attachment));
    if let Some(att) = resolved_attachment
        && !cap_map.contains_key("attachment")
    {
        cap_map.insert("attachment".into(), Value::Bool(att));
    }
    if let Some(ref p) = pricing
        && (has_provider_pricing || !cap_map.contains_key("pricing"))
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
    if let Some(ref lim) = final_limit {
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
    if let Some(ref def) = default_reasoning_effort {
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
    if let Some(ref p) = pricing {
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

    let kin_ver = versionless_kin_and_version(bare);
    let base_family = kin_ver.as_ref().and_then(|(k, _)| base_family_from_kin(k));
    let vendor_scope = keys.as_ref().and_then(|k| {
        k.explicit_vendor
            .as_deref()
            .map(|ev| normalize_maker_catalog(ev).unwrap_or(ev).to_string())
            .or_else(|| k.vendor_keys.first().cloned())
    });

    Some(EnrichedCandidate {
        out: Value::Object(out_obj),
        eligible_for_recommendation,
        generation,
        is_secondary_unversioned,
        is_catalog_miss,
        kin_ver,
        base_family,
        vendor_scope,
        non_chat: non_chat || utility_non_chat || pure_passthrough,
        legacy_gen,
        known_non_reasoning,
        direct_disabled_reasoning,
        resolved_disabled_reasoning,
        catalog_source,
        reasoning_efforts,
        default_reasoning_effort,
        limit: final_limit,
        pricing,
    })
}

struct BatchDonor {
    idx: usize,
    exact_kin: String,
    base_key: String,
    is_base_canonical: bool,
    ver: Vec<u32>,
    vendor_scope: Option<String>,
    efforts: Vec<String>,
    reasoning_disabled: bool,
    default_effort: Option<String>,
    limit: Option<ModelLimit>,
    pricing: Option<ModelPricing>,
}

/// 在同一供应商批次内为仍缺思考档位、默认档位或上下文上限的新版本模型执行同家族兄弟兜底继承。
///
/// 显式禁用推理的兄弟（`direct_disabled_reasoning || known_non_reasoning || resolved_disabled_reasoning`）
/// 同样参与竞争排序：若最高优先级兄弟禁用推理，则直接阻断继承，绝不退回更低层级变体或更老版本。
fn apply_batch_sibling_inheritance(candidates: &mut [EnrichedCandidate]) {
    let donors: Vec<BatchDonor> = candidates
        .iter()
        .enumerate()
        .filter_map(|(idx, c)| {
            if c.non_chat || c.legacy_gen {
                return None;
            }
            let reasoning_disabled = c.reasoning_efforts.is_empty()
                && (c.direct_disabled_reasoning
                    || c.known_non_reasoning
                    || c.resolved_disabled_reasoning);
            if c.reasoning_efforts.is_empty()
                && !reasoning_disabled
                && c.default_reasoning_effort.is_none()
                && c.limit.is_none()
                && c.pricing.is_none()
            {
                return None;
            }
            let (exact_kin, ver) = c.kin_ver.as_ref()?;
            let is_base_canonical = c.base_family.is_none();
            let base_key = c.base_family.clone().unwrap_or_else(|| exact_kin.clone());
            Some(BatchDonor {
                idx,
                exact_kin: exact_kin.clone(),
                base_key,
                is_base_canonical,
                ver: ver.clone(),
                vendor_scope: c.vendor_scope.clone(),
                efforts: c.reasoning_efforts.clone(),
                reasoning_disabled,
                default_effort: c.default_reasoning_effort.clone(),
                limit: c.limit.clone(),
                pricing: c.pricing.clone(),
            })
        })
        .collect();
    if donors.is_empty() {
        return;
    }

    for (idx, cand) in candidates.iter_mut().enumerate() {
        if cand.non_chat || cand.legacy_gen {
            continue;
        }
        let needs_reasoning = cand.reasoning_efforts.is_empty()
            && cand.catalog_source == "none"
            && !cand.known_non_reasoning
            && !cand.direct_disabled_reasoning
            && !cand.resolved_disabled_reasoning;
        let needs_default =
            !cand.reasoning_efforts.is_empty() && cand.default_reasoning_effort.is_none();
        let needs_limit = cand.limit.is_none();
        let needs_pricing = cand.pricing.is_none();
        if !needs_reasoning && !needs_default && !needs_limit && !needs_pricing {
            continue;
        }
        let Some((want_kin, want_ver)) = cand.kin_ver.as_ref() else {
            continue;
        };
        let want_base = cand.base_family.as_deref().unwrap_or(want_kin.as_str());

        let pick_best = |pred: &dyn Fn(&BatchDonor) -> bool| -> Option<&BatchDonor> {
            let mut best: Option<(u8, &BatchDonor)> = None;
            for d in &donors {
                if d.idx == idx || !pred(d) {
                    continue;
                }
                if cand.vendor_scope.is_some()
                    && d.vendor_scope.is_some()
                    && cand.vendor_scope != d.vendor_scope
                {
                    continue;
                }
                let cmp = cmp_version_tuple(&d.ver, want_ver);
                if cmp == Ordering::Greater {
                    continue;
                }
                let tier = if d.exact_kin == *want_kin {
                    2u8
                } else if d.base_key == want_base && d.is_base_canonical {
                    1u8
                } else if d.base_key == want_base && cmp == Ordering::Less {
                    0u8
                } else {
                    continue;
                };
                if best.as_ref().is_none_or(|(bt, bd)| {
                    tier.cmp(bt)
                        .then_with(|| cmp_version_tuple(&d.ver, &bd.ver))
                        .then_with(|| d.reasoning_disabled.cmp(&bd.reasoning_disabled))
                        == Ordering::Greater
                }) {
                    best = Some((tier, d));
                }
            }
            best.map(|(_, d)| d)
        };

        if needs_reasoning
            && let Some(donor) = pick_best(&|d| !d.efforts.is_empty() || d.reasoning_disabled)
            && !donor.reasoning_disabled
            && !donor.efforts.is_empty()
        {
            cand.reasoning_efforts = donor.efforts.clone();
            cand.catalog_source = "provider_family";
            if let Some(obj) = cand.out.as_object_mut() {
                obj.insert("reasoning_efforts".into(), json!(cand.reasoning_efforts));
                obj.insert("supports_reasoning".into(), Value::Bool(true));
                obj.insert("catalog_source".into(), json!(cand.catalog_source));
                if let Some(cap) = obj.get_mut("capabilities").and_then(Value::as_object_mut) {
                    cap.insert("reasoning".into(), Value::Bool(true));
                }
            }
        }

        if !cand.reasoning_efforts.is_empty()
            && cand.default_reasoning_effort.is_none()
            && let Some(donor) = pick_best(&|d| {
                d.default_effort
                    .as_ref()
                    .is_some_and(|def| cand.reasoning_efforts.contains(def))
            })
            && let Some(def) = donor.default_effort.clone()
        {
            cand.default_reasoning_effort = Some(def.clone());
            if let Some(obj) = cand.out.as_object_mut() {
                obj.insert("default_reasoning_effort".into(), json!(def));
            }
        }

        if needs_limit
            && let Some(donor) = pick_best(&|d| d.limit.is_some())
            && let Some(lim) = donor.limit.clone()
        {
            let mut lobj = Map::new();
            if let Some(c) = lim.context {
                lobj.insert("context".into(), json!(c));
            }
            if let Some(o) = lim.output {
                lobj.insert("output".into(), json!(o));
            }
            if !lobj.is_empty()
                && let Some(obj) = cand.out.as_object_mut()
            {
                obj.insert("limit".into(), Value::Object(lobj));
            }
            cand.limit = Some(lim);
        }

        if needs_pricing
            && let Some(donor) = donors.iter().find(|d| {
                d.idx != idx
                    && d.pricing.is_some()
                    && d.exact_kin == *want_kin
                    && cmp_version_tuple(&d.ver, want_ver) == Ordering::Equal
                    && !(cand.vendor_scope.is_some()
                        && d.vendor_scope.is_some()
                        && cand.vendor_scope != d.vendor_scope)
            })
            && let Some(p) = donor.pricing.clone()
        {
            let pj = p.to_json();
            if let Some(obj) = cand.out.as_object_mut() {
                obj.insert("pricing".into(), pj.clone());
                if let Some(cap) = obj.get_mut("capabilities").and_then(Value::as_object_mut) {
                    cap.insert("pricing".into(), pj);
                }
            }
            cand.pricing = Some(p);
        }
    }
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
    let mut has_catalog_misses = false;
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

        if candidates.iter().any(|c| c.is_catalog_miss) {
            has_catalog_misses = true;
        }

        // 同批次兄弟兜底继承（在目录与离线矩阵均未命中时，为同家族新版本补齐档位、默认档位与上限）。
        apply_batch_sibling_inheritance(&mut candidates);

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
        "has_catalog_misses": has_catalog_misses,
        "results": results,
    }))
}
