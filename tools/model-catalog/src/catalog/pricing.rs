use std::cmp::Ordering;

use serde_json::{Map, Value};

use crate::keys::{
    ResolvedLookupKeys, bare_lookup_candidates, bare_model_id, cmp_version_tuple,
    resolve_lookup_keys, vendor_matches_target, versionless_kin_and_version,
};
use crate::matrix::is_non_chat_utility_id;
use crate::parser::ModelPricing;

use super::{IndexedCatalog, lookup_catalog_metadata, ordered_sibling_catalogs};

const PRICING_ALIAS_SUFFIXES: &[&str] = &[
    "-fast",
    "-ultrafast",
    "-priority",
    "-turbo",
    "-realtime",
    "-flex",
    "-batch",
];

fn strip_pricing_alias_suffix(bare: &str) -> Option<String> {
    let mut cur = bare;
    let mut changed = false;
    loop {
        let mut matched = false;
        for suffix in PRICING_ALIAS_SUFFIXES {
            if let Some(head) = cur.strip_suffix(suffix)
                && !head.is_empty()
            {
                cur = head;
                changed = true;
                matched = true;
                break;
            }
        }
        if !matched {
            break;
        }
    }
    changed.then(|| cur.to_string())
}

pub(crate) fn lookup_alias_sibling_pricing(
    indexed: &IndexedCatalog,
    provider_id: &str,
    keys: &ResolvedLookupKeys,
) -> Option<ModelPricing> {
    if indexed.catalog.providers.is_empty() || is_non_chat_utility_id(&keys.bare) {
        return None;
    }

    if let Some(stripped_bare) = strip_pricing_alias_suffix(&keys.bare) {
        let alias_keys = ResolvedLookupKeys {
            full_lower: stripped_bare.clone(),
            cands: bare_lookup_candidates(&stripped_bare),
            bare: stripped_bare,
            explicit_vendor: keys.explicit_vendor.clone(),
            vendor_keys: keys.vendor_keys.clone(),
        };
        if let Some(pricing) = lookup_catalog_metadata(indexed, provider_id, &alias_keys)
            .and_then(|entry| entry.pricing)
        {
            return Some(pricing);
        }
    }

    let (want_kin, want_ver) = versionless_kin_and_version(&keys.bare)?;
    let catalogs = ordered_sibling_catalogs(provider_id, keys);
    let mut best: Option<(u8, ModelPricing)> = None;

    for (prov_key, prio, is_agg_cat) in &catalogs {
        let Some(models) = indexed.catalog.providers.get(prov_key) else {
            continue;
        };
        let Some(bucket) = indexed
            .kin_by_provider
            .get(prov_key)
            .and_then(|m| m.get(&want_kin))
        else {
            continue;
        };
        for cand in bucket {
            if cmp_version_tuple(&cand.ver, &want_ver) != Ordering::Equal {
                continue;
            }
            if (*is_agg_cat || cand.vendor_head.is_some())
                && !vendor_matches_target(cand.vendor_head.as_deref(), keys)
            {
                continue;
            }
            let Some(pricing) = models
                .get(&cand.model_key)
                .and_then(|entry| entry.pricing.as_ref())
            else {
                continue;
            };
            if best
                .as_ref()
                .is_none_or(|(best_prio, _)| *prio > *best_prio)
            {
                best = Some((*prio, pricing.clone()));
            }
        }
    }

    best.map(|(_, pricing)| pricing)
}

pub fn lookup_model_pricing(
    indexed: &IndexedCatalog,
    provider_id: &str,
    model_id: &str,
) -> Option<ModelPricing> {
    let bare = bare_model_id(model_id);
    if indexed.catalog.providers.is_empty() || bare.is_empty() || is_non_chat_utility_id(&bare) {
        return None;
    }
    let keys = resolve_lookup_keys(provider_id, model_id)?;
    lookup_catalog_metadata(indexed, provider_id, &keys)
        .and_then(|entry| entry.pricing)
        .or_else(|| lookup_alias_sibling_pricing(indexed, provider_id, &keys))
        .map(|mut pricing| {
            if pricing.source.is_none() {
                pricing.source = Some("catalog".to_string());
            }
            pricing
        })
}

pub fn query_model_prices(indexed: Option<&IndexedCatalog>, call: &Value) -> Value {
    let provider_id = call
        .get("provider_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    let mut requested: Vec<String> = Vec::new();
    let push_id = |raw: &str, list: &mut Vec<String>| {
        let id = raw.trim();
        if !id.is_empty() && !list.iter().any(|x| x == id) && list.len() < 64 {
            list.push(id.to_string());
        }
    };
    if let Some(arr) = call.get("model_ids").and_then(Value::as_array) {
        for v in arr.iter().filter_map(Value::as_str) {
            push_id(v, &mut requested);
        }
    } else if let Some(single) = call.get("model_id").and_then(Value::as_str) {
        push_id(single, &mut requested);
    }

    let catalog_populated = indexed.is_some_and(|c| !c.is_empty());
    let mut prices = Map::new();
    if let Some(cat) = indexed.filter(|c| !c.is_empty()) {
        for id in &requested {
            if let Some(pricing) = lookup_model_pricing(cat, provider_id, id) {
                prices.insert(id.clone(), pricing.to_json());
            }
        }
    }

    serde_json::json!({
        "source": "models.dev",
        "catalog_populated": catalog_populated,
        "prices": Value::Object(prices),
    })
}
