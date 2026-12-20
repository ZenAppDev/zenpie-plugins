use std::collections::BTreeSet;
use std::sync::{Arc, Barrier, Mutex};

use serde_json::json;

use crate::affinity::{BindOutcome, BindParams};
use crate::breaker::{BreakerState, CallPermit, GroupLatencyWindow, acquire_call_slot};
use crate::config::DecisionConfig;
use crate::{State, affinity, breaker, record_with_env, select_with_env};

use super::{MockEnv, StepInput, decision_settings, route_step};

// -------------------------------------------------------- R1–R4 多线程 Barrier 竞态回归

#[test]
fn concurrent_8_threads_40_sessions_single_shard_zero_lost_updates() {
    let cfg = decision_settings("systemone", 32);
    let env = MockEnv::new();
    let mut st = State::default();

    // 先顺序写入前 32 个会话（s_0..s_31）
    for i in 0..32usize {
        env.push_jev_choice("opus-deep", 0.9, 40);
        let _ = route_step(
            &cfg,
            &mut st,
            &env,
            StepInput::new(&format!("s_{i:02}"), 1_000 + i as u64, "h"),
        );
    }

    // 8 线程 + Barrier 并发写入最近 8 个会话（s_32..s_39）
    for _ in 0..8 {
        env.push_jev_choice("opus-deep", 0.9, 40);
    }
    let bar = Arc::new(Barrier::new(8));
    std::thread::scope(|s| {
        for idx in 32..40usize {
            let env_c = env.clone();
            let cfg_c = cfg.clone();
            let bar_c = Arc::clone(&bar);
            s.spawn(move || {
                let mut local_st = State::default();
                bar_c.wait();
                let out = route_step(
                    &cfg_c,
                    &mut local_st,
                    &env_c,
                    StepInput::new(&format!("s_{idx:02}"), 2_000, "h"),
                );
                assert_eq!(out["decision"]["status"], "selected");
            });
        }
    });

    // 最近 8 个全部命中亲和，最早 8 个全部被淘汰，累计 created == 40 零丢数
    let calls_after_write = env.http_count();
    for idx in 32..40usize {
        let out = route_step(
            &cfg,
            &mut st,
            &env,
            StepInput::new(&format!("s_{idx:02}"), 2_010, "h"),
        );
        assert_eq!(
            out["decision"]["status"], "affinity_hit",
            "并发写入的近期会话 s_{idx:02} 必须全部命中"
        );
    }
    assert_eq!(env.http_count(), calls_after_write);
    for idx in 0..8usize {
        let step1 = select_with_env(
            &cfg,
            &mut st,
            &json!({
                "op": "route", "model": "smart-coding", "protocol": "anthropic",
                "now_ms": 2_010, "session_key": format!("s_{idx:02}"), "first_user_hash": "h",
                "has_images": false, "is_compact": false, "prompt_digest": null
            }),
            &env,
        );
        assert_eq!(
            step1["need_prompt_digest"], true,
            "最早会话 s_{idx:02} 必须已淘汰"
        );
    }
    let status = select_with_env(
        &cfg,
        &mut st,
        &json!({"op": "status", "now_ms": 2_010}),
        &env,
    );
    assert_eq!(status["affinity"]["created"], 40);
    assert_eq!(status["affinity"]["entries"], 32);
}

#[test]
fn concurrent_first_turn_same_session_converges_to_first_winner() {
    let cfg = decision_settings("systemone", 10_000);
    let env = MockEnv::new();
    let eligible_keys: BTreeSet<String> = [
        "provider-std/anthropic/claude-opus-4-6".to_string(),
        "provider-std/anthropic/claude-sonnet-4-5".to_string(),
    ]
    .into_iter()
    .collect();

    let bar = Arc::new(Barrier::new(2));
    let results: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    std::thread::scope(|s| {
        for (cid, ckey) in [
            ("opus-deep", "provider-std/anthropic/claude-opus-4-6"),
            ("sonnet-default", "provider-std/anthropic/claude-sonnet-4-5"),
        ] {
            let env_c = env.clone();
            let bar_c = Arc::clone(&bar);
            let keys_c = eligible_keys.clone();
            let res_c = Arc::clone(&results);
            s.spawn(move || {
                bar_c.wait();
                let outcome = affinity::bind_after_decision(
                    &env_c,
                    &BindParams {
                        session_key: "sk_same",
                        route_group: "smart-coding",
                        candidate_id: cid,
                        candidate_key: ckey,
                        first_user_hash: "h1",
                        total_capacity: 10_000,
                        now_ms: 1_000,
                        ttl_ms: 3_600_000,
                        was_broken: false,
                        eligible_healthy_keys: &keys_c,
                    },
                );
                let final_id = match outcome {
                    BindOutcome::BoundNew => cid.to_string(),
                    BindOutcome::AdoptedExisting { candidate_id, .. } => candidate_id,
                };
                res_c.lock().expect("lock").push(final_id);
            });
        }
    });
    let got = results.lock().expect("lock").clone();
    assert_eq!(got.len(), 2);
    assert_eq!(got[0], got[1], "首轮并发请求必须收敛到同一胜出候选");
    let status = select_with_env(
        &cfg,
        &mut State::default(),
        &json!({"op": "status", "now_ms": 1_000}),
        &env,
    );
    assert_eq!(status["affinity"]["created"], 1, "created 只计 1 次");
}

#[test]
fn breaker_cooldown_expiry_8_threads_barrier_allows_single_probe() {
    let cfg = decision_settings("systemone", 10_000);
    let dec = DecisionConfig::from_route(&cfg["routes"][0], &cfg).expect("cfg");
    let env = MockEnv::new();

    // 预置熔断器为 Open 且冷却正好在 t = 10_000 到期
    let key = breaker::latency_storage_key("smart-coding");
    let win = GroupLatencyWindow {
        state: BreakerState::Open,
        cooldown_until_ms: 10_000,
        ..GroupLatencyWindow::default()
    };
    let _: () = affinity::cas_update_json::<_, GroupLatencyWindow, _, _>(&env, &key, |w| {
        *w = win.clone();
        (true, ())
    });

    let bar = Arc::new(Barrier::new(8));
    let permits: Arc<Mutex<Vec<CallPermit>>> = Arc::new(Mutex::new(Vec::new()));
    std::thread::scope(|s| {
        for _ in 0..8 {
            let env_c = env.clone();
            let dec_c = dec.clone();
            let bar_c = Arc::clone(&bar);
            let out_c = Arc::clone(&permits);
            s.spawn(move || {
                bar_c.wait();
                let p = acquire_call_slot(&env_c, "smart-coding", &dec_c, 10_000);
                out_c.lock().expect("lock").push(p);
            });
        }
    });

    let got = permits.lock().expect("lock").clone();
    let probe_count = got
        .iter()
        .filter(|p| {
            matches!(
                p,
                CallPermit::Probe {
                    effective_timeout_ms: 800
                }
            )
        })
        .count();
    let skip_count = got
        .iter()
        .filter(|p| matches!(p, CallPermit::SkipBreakerOpen))
        .count();
    assert_eq!(probe_count, 1, "冷却到期瞬间严格只放行 1 次单探测");
    assert_eq!(skip_count, 7, "其余 7 个并发请求必须 0ms 短路");
}

#[test]
fn stale_on_outcome_failure_does_not_delete_rebound_new_candidate() {
    let cfg = decision_settings("systemone", 10_000);
    let env = MockEnv::new();
    let mut st = State::default();

    // t = 1000 时会话已绑定新目标 opus-deep
    env.push_jev_choice("opus-deep", 0.9, 50);
    let _ = route_step(&cfg, &mut st, &env, StepInput::new("sk_race", 1_000, "h1"));

    // 第 1 轮迟到的旧目标 sonnet-default 失败清理在 now_ms = 999 与 now_ms = 1050（流式中途断流晚到）分别到达
    for stale_ts in [999u64, 1_050u64] {
        record_with_env(
            &cfg,
            &mut st,
            &json!({
                "target": "provider", "plugin": "provider-std", "provider": "anthropic",
                "model": "claude-sonnet-4-5", "id": "sonnet-default", "ok": false,
                "affinity_break": true, "clear_affinity": true,
                "session_key": "sk_race", "route_model": "smart-coding",
                "first_user_hash": "h1", "now_ms": stale_ts
            }),
            &env,
        );
    }

    let r = route_step(&cfg, &mut st, &env, StepInput::new("sk_race", 1_100, "h1"));
    assert_eq!(r["decision"]["status"], "affinity_hit");
    assert_eq!(r["decision"]["chosen_candidate"], "opus-deep");
}
