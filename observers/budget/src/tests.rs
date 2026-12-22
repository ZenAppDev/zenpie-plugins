use super::*;
use zenpie_decl::{
    StatusTone, validate_actions, validate_config_schema, validate_layout, validate_status_view,
    validate_tree,
};

#[test]
fn ledger_aggregates_tokens_spend_and_triggers_deduped_alerts() {
    let cfg = BudgetSettings::from_json(&json!({
        "daily_budget_usd": 1.0,
        "warn_ratio": 0.5,
        "model_rates": {
            "claude-opus": { "input_per_1m": 15.0, "output_per_1m": 75.0 }
        }
    }));
    let mut ledger = Ledger::default();

    let ev1 = json!({
        "timestamp_ms": 1_765_324_800_000u64,
        "model": "claude-opus-4-6",
        "agent_id": "claude",
        "usage": { "input_tokens": 10_000, "output_tokens": 5_000 }
    });
    let alert1 = ledger
        .apply_event("request.completed", &ev1, &cfg)
        .expect("warn alert");
    assert_eq!(alert1.severity, "warn");
    assert_eq!(alert1.period, "daily");
    ledger.last_alert_key = alert1.dedup_key;

    let ev2 = json!({
        "timestamp_ms": 1_765_324_900_000u64,
        "model": "claude-opus-4-6",
        "agent_id": "claude",
        "usage": { "input_tokens": 1_000, "output_tokens": 1_000 }
    });
    assert!(
        ledger
            .apply_event("request.completed", &ev2, &cfg)
            .is_none()
    );

    let ev3 = json!({
        "timestamp_ms": 1_765_325_000_000u64,
        "model": "claude-opus-4-6",
        "agent_id": "codex",
        "usage": { "input_tokens": 10_000, "output_tokens": 6_000 }
    });
    let alert3 = ledger
        .apply_event("request.completed", &ev3, &cfg)
        .expect("exceeded alert");
    assert_eq!(alert3.severity, "exceeded");

    let restored = Ledger::from_json(&ledger.to_json());
    assert_eq!(restored.total.requests, 3);
    assert_eq!(restored.by_agent.len(), 2);
    assert_eq!(restored.by_model["claude-opus-4-6"].requests, 3);
}

#[test]
fn ui_decl_schema_actions_and_status_pass_zenpie_decl_validators() {
    let ok_http = BudgetSettings::from_json(&json!({
        "webhook_url": "http://alertmanager.corp.internal:9093/hook"
    }));
    assert_eq!(
        ok_http.valid_webhook_url().expect("intranet http webhook"),
        Some("http://alertmanager.corp.internal:9093/hook")
    );
    let ok_local = BudgetSettings::from_json(&json!({
        "webhook_url": "http://127.0.0.1:8080/budget"
    }));
    assert!(ok_local.valid_webhook_url().is_ok());

    let cfg = BudgetSettings::from_json(&json!({
        "daily_budget_usd": 5.0,
        "webhook_url": "http://169.254.169.254/latest/meta-data"
    }));
    let ledger = Ledger::default();
    let desc = build_ui_describe(&ledger, &cfg);
    validate_layout(desc.layout.as_ref().expect("layout")).expect("layout");
    for node in &desc.nodes {
        validate_tree(node).expect("node");
    }
    validate_config_schema(desc.config_schema.as_ref().expect("schema")).expect("schema");
    validate_actions(&desc.actions).expect("actions");
    let status = desc.status.as_ref().expect("status");
    validate_status_view(status).expect("status");
    assert_eq!(status.tone, StatusTone::Warn);
    assert!(!status.notices.is_empty());
}

#[test]
fn explicit_cost_usd_and_pricing_with_cache_and_reasoning_tokens() {
    let cfg = BudgetSettings::default();
    let mut ledger = Ledger::default();

    let ev1 = json!({
        "timestamp_ms": 1_765_324_800_000u64,
        "model": "claude-opus-4-6",
        "agent_id": "claude",
        "cost": { "billed_usd": 0.42, "list_usd": 0.42, "billing_mode": "payg" },
        "usage": {
            "input_tokens": 11_000,
            "output_tokens": 500,
            "cache_read_tokens": 8_000,
            "cache_write_tokens": 2_000,
            "reasoning_tokens": 300
        }
    });
    ledger.apply_event("request.completed", &ev1, &cfg);
    assert!((ledger.total.estimated_cost_usd - 0.42).abs() < 1e-9);
    assert_eq!(ledger.total.cache_read_tokens, 8_000);
    assert_eq!(ledger.total.cache_write_tokens, 2_000);
    assert_eq!(ledger.total.reasoning_tokens, 300);

    let ev2 = json!({
        "timestamp_ms": 1_765_324_900_000u64,
        "model": "gpt-5.4",
        "agent_id": "codex",
        "pricing": {
            "input": 2.0,
            "output": 8.0,
            "cache_read": 0.5,
            "cache_write": 2.5,
            "reasoning": 10.0
        },
        "usage": {
            "input_tokens": 340_000,
            "output_tokens": 50_000,
            "cache_read_tokens": 200_000,
            "cache_write_tokens": 40_000,
            "reasoning_tokens": 10_000
        }
    });
    ledger.apply_event("request.completed", &ev2, &cfg);
    let expected = 0.42
        + (100_000.0 * 2.0 + 200_000.0 * 0.5 + 40_000.0 * 2.5 + 40_000.0 * 8.0 + 10_000.0 * 10.0)
            / 1_000_000.0;
    assert!((ledger.total.estimated_cost_usd - expected).abs() < 1e-9);
    let restored = Ledger::from_json(&ledger.to_json());
    assert_eq!(restored.total.cache_read_tokens, 208_000);
    assert_eq!(restored.total.cache_write_tokens, 42_000);
    assert_eq!(restored.total.reasoning_tokens, 10_300);
}
