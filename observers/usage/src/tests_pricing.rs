use serde_json::{Value, json};

use crate::ledger::UsageLedger;
use crate::queries::{query_list_traces, query_summary};
use crate::settings::UsageSettings;
use crate::tests::ingest_for_test;
use crate::trace::{TraceRing, UsageTraceRecord};

fn event(request_id: &str, model: &str, provider: &str, mut extra: Value) -> Value {
    let mut base = json!({
        "request_id": request_id,
        "started_at_ms": 1_700_000_000_000u64,
        "surface": "inference",
        "model": model,
        "provider": provider,
        "billing_mode": "payg",
        "status": 200,
        "usage": {
            "input_tokens": 1_000_000,
            "output_tokens": 500_000,
            "cache_read_tokens": 0,
            "cache_write_tokens": 0
        }
    });
    if let Some(obj) = extra.as_object_mut() {
        for (k, v) in obj.clone() {
            base.as_object_mut().unwrap().insert(k, v);
        }
    }
    base
}

#[test]
fn zero_unpriced_gateway_cost_does_not_short_circuit_plugin_fallbacks() {
    let mut payload = event(
        "req_unpriced",
        "some-model",
        "relay-a",
        json!({
            "cost": {"billed_usd": 0.0, "list_usd": 0.0, "has_pricing": false, "billing_mode": "payg"},
            "pricing": {"input": 2.0, "output": 10.0, "cache_read": 0.2, "cache_write": 2.5}
        }),
    );
    let cfg = UsageSettings::default();
    let rec =
        UsageTraceRecord::from_observer_event("request.completed", &payload, &cfg).expect("record");
    assert!(rec.has_pricing);
    assert!(
        (rec.billed_cost_usd - 7.0).abs() < 1e-6,
        "{}",
        rec.billed_cost_usd
    );
    assert!((rec.list_cost_usd - 7.0).abs() < 1e-6);

    payload.as_object_mut().unwrap().remove("pricing");
    let rec_default = UsageTraceRecord::from_observer_event(
        "request.completed",
        &payload,
        &UsageSettings {
            default_input_per_1m: 1.0,
            default_output_per_1m: 3.0,
            ..UsageSettings::default()
        },
    )
    .expect("default record");
    assert!(rec_default.has_pricing);
    assert!((rec_default.billed_cost_usd - 2.5).abs() < 1e-6);
}

#[test]
fn upstream_or_explicit_zero_priced_cost_is_respected_without_repricing() {
    let payload = event(
        "req_free_priced",
        "free-model",
        "relay-a",
        json!({
            "cost": {"billed_usd": 0.0, "list_usd": 0.0, "has_pricing": true, "billing_mode": "payg"},
            "pricing": {"input": 99.0, "output": 99.0}
        }),
    );
    let rec = UsageTraceRecord::from_observer_event(
        "request.completed",
        &payload,
        &UsageSettings::default(),
    )
    .expect("record");
    assert!(rec.has_pricing);
    assert_eq!(rec.billed_cost_usd, 0.0);
    assert_eq!(rec.list_cost_usd, 0.0);
}

#[test]
fn model_price_rules_prioritize_qualified_then_any_provider_then_wildcards() {
    let map = json!({
        "my-relay/gpt-5.4": {"input": 1.0, "output": 2.0},
        "*/gpt-5.4": [2.0, 4.0],
        "my-relay/*": [0.5, 1.5, 0.05, 0.6],
        "gpt-5.4": {"input": 9.0, "output": 9.0},
        "claude-sonnet-*": {"input": 3.0, "output": 15.0}
    });
    let cfg = UsageSettings::from_json(&json!({ "model_prices": map }));
    let text_cfg = UsageSettings::from_json(&json!({ "model_prices": map.to_string() }));
    assert_eq!(cfg.model_prices.len(), text_cfg.model_prices.len());
    assert_eq!(cfg.model_prices.len(), 5);
    let cases = [
        (
            "my-relay",
            "gpt-5.4",
            1.0 * 1_000_000.0 / 1e6 + 2.0 * 500_000.0 / 1e6,
        ),
        ("other-relay", "gpt-5.4", 2.0 + 2.0),
        ("my-relay", "other-model", 0.5 + 0.75),
    ];
    for (i, (prov, model, want)) in cases.into_iter().enumerate() {
        let payload = event(&format!("req_rule_{i}"), model, prov, json!({}));
        let rec = UsageTraceRecord::from_observer_event("request.completed", &payload, &cfg)
            .expect("record");
        assert!(rec.has_pricing, "{prov}/{model}");
        assert!(
            (rec.billed_cost_usd - want).abs() < 1e-4,
            "{prov}/{model}: {} vs {want}",
            rec.billed_cost_usd
        );
    }

    let json_cfg = UsageSettings::from_json(&json!({
        "model_prices": {"openai/gpt-5.4": {"input": 5, "output": 15, "cache_read": 0.5}}
    }));
    let p2 = json!({
        "request_id": "req_json_rule",
        "started_at_ms": 1_700_000_000_000u64,
        "model": "gpt-5.4",
        "provider": "openai",
        "billing_mode": "payg",
        "usage": {"input_tokens": 1_000_000, "output_tokens": 100_000, "cache_read_tokens": 500_000}
    });
    let r2 =
        UsageTraceRecord::from_observer_event("request.completed", &p2, &json_cfg).expect("r2");
    let expected = 2.5 + 0.25 + 1.5;
    assert!(
        (r2.list_cost_usd - expected).abs() < 1e-4,
        "got {}",
        r2.list_cost_usd
    );
}

#[test]
fn one_hour_cache_fallback_matches_claude_vs_non_claude_rule() {
    let mk = |model: &str| {
        json!({
            "request_id": format!("req_cw_{model}"),
            "started_at_ms": 1_700_000_000_000u64,
            "model": model,
            "billing_mode": "payg",
            "usage": {"input_tokens": 1000, "output_tokens": 0, "cache_write_tokens": 1000, "cache_write_1h_tokens": 1000},
            "pricing": {"input": 4.0, "output": 16.0, "cache_write": 4.0}
        })
    };
    let gpt = UsageTraceRecord::from_observer_event(
        "request.completed",
        &mk("gpt-5.4"),
        &UsageSettings::default(),
    )
    .unwrap();
    assert!((gpt.list_cost_usd - 0.004).abs() < 1e-6);
    let claude = UsageTraceRecord::from_observer_event(
        "request.completed",
        &mk("claude-sonnet-4-5"),
        &UsageSettings::default(),
    )
    .unwrap();
    assert!((claude.list_cost_usd - 0.008).abs() < 1e-6);
}

#[test]
fn unpriced_payg_requests_aggregate_into_summary_and_list_but_subscription_and_local_do_not() {
    let cfg = UsageSettings::default();
    let mut ledger = UsageLedger::default();
    let mut ring = TraceRing::default();

    let unknown1 = event(
        "req_u1",
        "unknown-a",
        "relay-x",
        json!({
            "cost": {"billed_usd": 0.0, "list_usd": 0.0, "has_pricing": false, "billing_mode": "payg"}
        }),
    );
    let unknown2 = event(
        "req_u2",
        "unknown-a",
        "relay-x",
        json!({
            "cost": {"billed_usd": 0.0, "list_usd": 0.0, "has_pricing": false, "billing_mode": "payg"},
            "usage": {"input_tokens": 2_000_000, "output_tokens": 1_000_000}
        }),
    );
    let sub = event(
        "req_sub",
        "claude-sub",
        "anthropic",
        json!({
            "billing_mode": "subscription",
            "cost": {"billed_usd": 0.0, "list_usd": 0.0, "has_pricing": false, "billing_mode": "subscription"}
        }),
    );
    let local = event(
        "req_local",
        "local-qwen",
        "ollama",
        json!({
            "billing_mode": "local",
            "cost": {"billed_usd": 0.0, "list_usd": 0.0, "has_pricing": false, "billing_mode": "local"}
        }),
    );

    for p in [&unknown1, &unknown2, &sub, &local] {
        assert!(ingest_for_test(
            "request.completed",
            p,
            &cfg,
            &mut ledger,
            &mut ring
        ));
    }

    assert_eq!(ledger.total.unpriced_requests, 2);
    let sum = query_summary(&ledger, &ring, &json!({"range": "all"}));
    assert_eq!(sum["unpriced_requests"], json!(2));
    assert_eq!(sum["by_model"]["unknown-a"]["unpriced_requests"], json!(2));
    assert_eq!(sum["by_model"]["claude-sub"]["unpriced_requests"], json!(0));
    assert_eq!(
        sum["by_billing_mode"]["local"]["unpriced_requests"],
        json!(0)
    );
    let ts = sum["timeseries"].as_array().expect("timeseries");
    assert_eq!(
        ts.iter()
            .map(|p| p["unpriced_requests"].as_u64().unwrap_or(0))
            .sum::<u64>(),
        2
    );

    let listed = query_list_traces(&ring, &Default::default(), &json!({}));
    let items = listed["items"].as_array().expect("items");
    let u1 = items
        .iter()
        .find(|i| i["request_id"] == "req_u1")
        .expect("u1");
    assert_eq!(u1["has_pricing"], json!(false));
    let sub_item = items
        .iter()
        .find(|i| i["request_id"] == "req_sub")
        .expect("sub");
    assert_eq!(sub_item["has_pricing"], json!(true));

    let old_json = u1.clone();
    let mut legacy = old_json.as_object().unwrap().clone();
    legacy.remove("has_pricing");
    let legacy_rec = UsageTraceRecord::from_json(&Value::Object(legacy)).expect("legacy");
    assert!(
        legacy_rec.has_pricing,
        "old disk traces default to priced/known"
    );
}
