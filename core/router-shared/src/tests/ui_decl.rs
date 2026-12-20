use serde_json::json;
use zenpie_decl::{PluginUiDescribe, validate_actions, validate_status_view};

use crate::{describe, invoke_action};

use super::settings;

#[test]
fn describe_validates_against_decl_1_1_status_and_actions() {
    let raw = describe(&settings());
    let ui: PluginUiDescribe = serde_json::from_value(raw).expect("parse PluginUiDescribe");
    validate_status_view(ui.status.as_ref().expect("status")).expect("valid status");
    validate_actions(&ui.actions).expect("valid actions");

    let ids: Vec<&str> = ui.actions.iter().map(|a| a.id.as_str()).collect();
    assert_eq!(ids, ["edit_route", "edit_alias", "set_default_route"]);

    let edit_route = &ui.actions[0];
    let route_keys: Vec<&str> = edit_route.inputs.iter().map(|f| f.key.as_str()).collect();
    assert_eq!(
        route_keys,
        ["name", "strategy", "allow_cross_zone_fallback"]
    );

    let edit_alias = &ui.actions[1];
    let alias_keys: Vec<&str> = edit_alias.inputs.iter().map(|f| f.key.as_str()).collect();
    assert_eq!(alias_keys, ["alias", "target"]);

    let default_route = &ui.actions[2];
    assert_eq!(default_route.inputs.len(), 1);
    assert_eq!(default_route.inputs[0].key, "default_route");
}

#[test]
fn validate_route_normalizes_valid_input_and_rejects_bad_routes() {
    // Wrapped WIT call envelope (`{"module":"default","call":{"action":...,"input":...}}`)
    let ok = invoke_action(&json!({
        "module": "default",
        "call": {
            "action": "validate_route",
            "input": {
                "name": "  coding  ",
                "strategy": "Round_Robin",
                "allow_cross_zone_fallback": true,
                "candidates": [{"plugin": "provider-std", "provider": "openai", "model": "gpt-5"}],
                "existing_names": ["fast", "smart"]
            }
        }
    }))
    .expect("valid route");
    assert_eq!(
        ok,
        json!({
            "name": "coding",
            "strategy": "round_robin",
            "allow_cross_zone_fallback": true
        })
    );

    // Default strategy & cross-zone fallback when omitted
    let defaults = invoke_action(&json!({
        "action": "validate_route",
        "input": {
            "name": "fast",
            "candidates": [{"plugin": "provider-std", "provider": "openai", "model": "gpt-5"}],
            "existing_names": ["fast"],
            "original_name": "fast"
        }
    }))
    .expect("editing same route name allowed via original_name");
    assert_eq!(defaults["strategy"], "failover");
    assert_eq!(defaults["allow_cross_zone_fallback"], false);

    // Empty name
    assert!(
        invoke_action(&json!({
            "action": "validate_route",
            "input": {"name": "   ", "candidates": [{}]}
        }))
        .is_err()
    );
    // Invalid strategy
    assert!(
        invoke_action(&json!({
            "action": "validate_route",
            "input": {"name": "fast", "strategy": "weighted", "candidates": [{}]}
        }))
        .is_err()
    );
    // Empty candidates
    assert!(
        invoke_action(&json!({
            "action": "validate_route",
            "input": {"name": "fast", "strategy": "failover", "candidates": []}
        }))
        .is_err()
    );
    // Duplicate name
    let dup = invoke_action(&json!({
        "action": "validate_route",
        "input": {
            "name": "fast",
            "strategy": "failover",
            "candidates": [{}],
            "existing_names": ["fast", "smart"]
        }
    }))
    .expect_err("duplicate rejected");
    assert!(dup.message.contains("已存在"));
}

#[test]
fn validate_alias_rejects_self_alias_and_cycles_and_accepts_chains() {
    // Valid multi-hop chain without cycle
    let ok = invoke_action(&json!({
        "module": "default",
        "call": {
            "action": "validate_alias",
            "input": {
                "alias": " default-chat ",
                "target": " coding ",
                "existing_aliases": {
                    "coding": "claude-sonnet-4"
                }
            }
        }
    }))
    .expect("valid alias");
    assert_eq!(ok, json!({"alias": "default-chat", "target": "coding"}));

    // Self-alias rejected
    let self_err = invoke_action(&json!({
        "action": "validate_alias",
        "input": {"alias": "fast", "target": "fast"}
    }))
    .expect_err("self alias rejected");
    assert!(self_err.message.contains("自身"));

    // 2-node cycle rejected
    let cycle2 = invoke_action(&json!({
        "action": "validate_alias",
        "input": {
            "alias": "a",
            "target": "b",
            "existing_aliases": {"b": "a"}
        }
    }))
    .expect_err("2-node cycle rejected");
    assert!(cycle2.message.contains("循环"));

    // 3-node cycle rejected
    let cycle3 = invoke_action(&json!({
        "action": "validate_alias",
        "input": {
            "alias": "a",
            "target": "b",
            "existing_aliases": {"b": "c", "c": "a"}
        }
    }))
    .expect_err("3-node cycle rejected");
    assert!(cycle3.message.contains("循环"));

    // Unsupported action rejected
    assert!(invoke_action(&json!({"action": "unknown_op"})).is_err());
}
