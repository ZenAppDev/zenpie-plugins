use serde_json::json;

use crate::catalog::{IndexedCatalog, lookup_model_pricing};
use crate::parser::parse_models_dev_slice;
use crate::query_model_prices;

fn sample_index() -> IndexedCatalog {
    let raw = serde_json::to_vec(&json!({
        "anthropic": {
            "models": {
                "claude-sonnet-4-5": {
                    "id": "claude-sonnet-4-5",
                    "cost": {
                        "input": 3.0,
                        "output": 15.0,
                        "cache_read": 0.3,
                        "cache_write": 3.75,
                        "cache_write_1h": 6.0
                    }
                }
            }
        },
        "openai": {
            "models": {
                "gpt-5.4": {
                    "id": "gpt-5.4",
                    "cost": {"input": 5.0, "output": 15.0, "cache_read": 0.5}
                }
            }
        },
        "deepseek": {
            "models": {
                "deepseek-chat": {
                    "id": "deepseek-chat",
                    "cost": {"input": 0.28, "output": 0.42, "cache_read": 0.028}
                }
            }
        }
    }))
    .expect("json");
    IndexedCatalog::new(parse_models_dev_slice(&raw).expect("parse"))
}

#[test]
fn pricing_lookup_resolves_maker_price_for_custom_relay_and_variants() {
    let idx = sample_index();

    let custom =
        lookup_model_pricing(&idx, "my-custom-relay", "claude-sonnet-4-5").expect("claude");
    assert_eq!(custom.input, Some(3.0));
    assert_eq!(custom.cache_write_1h, Some(6.0));
    assert_eq!(custom.source.as_deref(), Some("catalog"));

    let dotted = lookup_model_pricing(&idx, "my-custom-relay", "gpt-5.4").expect("gpt");
    assert_eq!(dotted.input, Some(5.0));

    let prefixed = lookup_model_pricing(&idx, "openrouter", "openai/gpt-5.4").expect("prefixed");
    assert_eq!(prefixed.output, Some(15.0));

    let dated = lookup_model_pricing(&idx, "some-relay", "deepseek-chat-20251001").expect("dated");
    assert_eq!(dated.input, Some(0.28));
}

#[test]
fn query_model_prices_returns_only_hits_and_handles_missing_catalog() {
    let empty = query_model_prices(None, &json!({"provider_id": "x", "model_ids": ["gpt-5.4"]}));
    assert_eq!(empty["catalog_populated"], json!(false));
    assert_eq!(empty["prices"], json!({}));

    let idx = sample_index();
    let call = json!({
        "provider_id": "my-custom-relay",
        "model_ids": ["gpt-5.4", "deepseek-chat", "nonexistent-model-xyz", "gpt-5.4"]
    });
    let out = query_model_prices(Some(&idx), &call);
    assert_eq!(out["catalog_populated"], json!(true));
    let prices = out["prices"].as_object().expect("prices");
    assert_eq!(prices.len(), 2);
    assert_eq!(prices["gpt-5.4"]["input"], json!(5.0));
    assert_eq!(prices["deepseek-chat"]["cache_read"], json!(0.028));
    assert!(prices.get("nonexistent-model-xyz").is_none());

    let single = query_model_prices(
        Some(&idx),
        &json!({"provider_id": "anthropic", "model_id": "claude-sonnet-4-5"}),
    );
    assert_eq!(single["prices"]["claude-sonnet-4-5"]["output"], json!(15.0));
}
