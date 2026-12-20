use serde_json::{Value, json};
use zenpie_plugin::PluginError;
use zenpie_plugins_kit::header;

use crate::affinity::{SHARD_COUNT_LARGE, active_shard_count, shard_capacity};
use crate::breaker::{
    GroupLatencyWindow, LatencySample, compute_effective_timeout_ms, quantiles_ms,
    should_trip_breaker,
};
use crate::config::DecisionConfig;
use crate::{BREAKER_THRESHOLD, HttpCallResult, State, record_with_env, select_with_env};

use super::{MockEnv, StepInput, decision_settings, route_step};

#[test]
fn static_routes_do_zero_mem_storage_io_and_return_structured_envelope() {
    let cfg = decision_settings("systemone", 10_000);
    let env = MockEnv::new();
    let mut st = State::default();
    let before = st.clone();
    let out = select_with_env(
        &cfg,
        &mut st,
        &json!({"op": "route", "model": "static-plain", "protocol": "openai", "now_ms": 1000, "session_key": "sk_1"}),
        &env,
    );
    assert!(
        out["candidates"].is_array(),
        "未开启决策组返回结构化 candidates 数组"
    );
    assert_eq!(
        out["decision"],
        Value::Null,
        "未开启决策组 decision 为 null"
    );
    assert_eq!(st, before, "静态 failover 不改写 State");
    assert_eq!(env.mem_io_counts(), (0, 0), "未开启决策组 0 mem.* 读写");
    assert_eq!(env.http_count(), 0);
}

#[test]
fn affinity_hit_renews_sliding_ttl_and_skips_digest() {
    let cfg = decision_settings("systemone", 10_000);
    let env = MockEnv::new();
    let mut st = State::default();

    env.push_jev_choice("opus-deep", 0.92, 80);
    let r1 = route_step(&cfg, &mut st, &env, StepInput::new("sk_a", 1_000, "h1"));
    assert_eq!(r1["decision"]["status"], "selected");
    assert_eq!(r1["decision"]["affinity"], "created");
    assert_eq!(r1["decision"]["chosen_candidate"], "opus-deep");
    assert_eq!(r1["candidates"][0]["id"], "opus-deep");
    assert_eq!(env.http_count(), 1);

    // t = 2000s：命中并顺延至 5600s，0 摘要、0 外呼
    let r2 = select_with_env(
        &cfg,
        &mut st,
        &json!({
            "op": "route", "model": "smart-coding", "protocol": "anthropic",
            "now_ms": 2_001_000, "session_key": "sk_a", "first_user_hash": "h1",
            "has_images": false, "is_compact": false, "prompt_digest": null
        }),
        &env,
    );
    assert_eq!(r2["decision"]["status"], "affinity_hit");
    assert_eq!(r2["decision"]["affinity"], "hit");
    assert_eq!(r2["decision"]["chosen_candidate"], "opus-deep");
    assert_eq!(env.http_count(), 1);

    // t = 5599s：仍在顺延后的 60 分钟内
    let r3 = route_step(&cfg, &mut st, &env, StepInput::new("sk_a", 5_599_000, "h1"));
    assert_eq!(r3["decision"]["status"], "affinity_hit");
    assert_eq!(env.http_count(), 1);

    // 闲置超过 60 分钟（5599s + 3601s = 9200s）：亲和过期，重新请求 prompt_digest
    let step1_expired = select_with_env(
        &cfg,
        &mut st,
        &json!({
            "op": "route", "model": "smart-coding", "protocol": "anthropic",
            "now_ms": 9_200_000, "session_key": "sk_a", "first_user_hash": "h1",
            "has_images": false, "is_compact": false, "prompt_digest": null
        }),
        &env,
    );
    assert_eq!(step1_expired["need_prompt_digest"], true);
}

#[test]
fn affinity_four_break_conditions_and_single_candidate_shortcut() {
    let cfg = decision_settings("systemone", 10_000);
    let env = MockEnv::new();
    let mut st = State::default();

    // 首轮锁定到纯文本候选 text-fast（supports_images = false）
    env.push_jev_choice("text-fast", 0.88, 60);
    let r1 = route_step(&cfg, &mut st, &env, StepInput::new("sk_cap", 1_000, "h1"));
    assert_eq!(r1["decision"]["chosen_candidate"], "text-fast");

    // 打破条件 2：带图片请求打破亲和 -> capability_mismatch
    env.push_jev_choice("opus-deep", 0.9, 60);
    let r2 = route_step(
        &cfg,
        &mut st,
        &env,
        StepInput {
            has_images: true,
            ..StepInput::new("sk_cap", 2_000, "h1")
        },
    );
    assert_eq!(r2["decision"]["affinity"], "broken");
    assert_eq!(
        r2["decision"]["affinity_break_reason"],
        "capability_mismatch"
    );
    assert_eq!(r2["decision"]["chosen_candidate"], "opus-deep");

    // 打破条件 3a：is_compact = true -> context_compacted
    env.push_jev_choice("sonnet-default", 0.85, 60);
    let r3 = route_step(
        &cfg,
        &mut st,
        &env,
        StepInput {
            is_compact: true,
            ..StepInput::new("sk_cap", 3_000, "h1")
        },
    );
    assert_eq!(r3["decision"]["affinity"], "broken");
    assert_eq!(r3["decision"]["affinity_break_reason"], "context_compacted");
    assert_eq!(r3["decision"]["chosen_candidate"], "sonnet-default");

    // 打破条件 3b：first_user_hash 变化 -> context_compacted
    env.push_jev_choice("opus-deep", 0.85, 60);
    let r4 = route_step(
        &cfg,
        &mut st,
        &env,
        StepInput::new("sk_cap", 4_000, "h2_compacted"),
    );
    assert_eq!(r4["decision"]["affinity"], "broken");
    assert_eq!(r4["decision"]["affinity_break_reason"], "context_compacted");
    assert_eq!(r4["decision"]["chosen_candidate"], "opus-deep");

    // 打破条件 1：目标连续失败 3 次 -> target_unhealthy
    for _ in 0..BREAKER_THRESHOLD {
        record_with_env(
            &cfg,
            &mut st,
            &json!({
                "target": "provider", "plugin": "provider-std", "provider": "anthropic",
                "model": "claude-opus-4-6", "ok": false, "affinity_break": true
            }),
            &env,
        );
    }
    env.push_jev_choice("sonnet-default", 0.9, 60);
    let r5 = route_step(
        &cfg,
        &mut st,
        &env,
        StepInput::new("sk_cap", 5_000, "h2_compacted"),
    );
    assert_eq!(r5["decision"]["affinity"], "broken");
    assert_eq!(r5["decision"]["affinity_break_reason"], "target_unhealthy");

    // 单候选免决策：令 sonnet-default 与 opus-deep 均不健康外加带图仅剩 1 候选
    // 单独配置一个仅 1 个支持图片候选的组验证 single_candidate
    let single_cfg = json!({
        "routes": [{
            "name": "smart-coding",
            "decision": {"enabled": true, "kind": "systemone", "base_url": "https://d.example/v1", "model": "jev", "pool": "p"},
            "candidates": [
                {"id": "text-only", "supports_images": false, "plugin": "p", "provider": "a", "model": "m1"},
                {"id": "vision-only", "supports_images": true, "plugin": "p", "provider": "b", "model": "m2"}
            ]
        }]
    });
    let env2 = MockEnv::new();
    let mut st2 = State::default();
    let rs = select_with_env(
        &single_cfg,
        &mut st2,
        &json!({
            "op": "route", "model": "smart-coding", "protocol": "openai",
            "now_ms": 1_000, "session_key": "sk_single", "first_user_hash": "h",
            "has_images": true, "is_compact": false, "prompt_digest": null
        }),
        &env2,
    );
    assert_eq!(rs["decision"]["status"], "single_candidate");
    assert_eq!(rs["decision"]["chosen_candidate"], "vision-only");
    assert_eq!(env2.http_count(), 0, "过滤后仅剩 1 候选绝不调决策");
}

#[test]
fn affinity_failover_rebind_never_switches_back_and_4xx_preserves() {
    let cfg = decision_settings("systemone", 10_000);
    let env = MockEnv::new();
    let mut st = State::default();

    env.push_jev_choice("sonnet-default", 0.9, 60);
    let r1 = route_step(&cfg, &mut st, &env, StepInput::new("sk_fb", 1_000, "h1"));
    assert_eq!(r1["decision"]["chosen_candidate"], "sonnet-default");

    // 常规 400（affinity_break = false）：既不增失败计数也不破亲和
    record_with_env(
        &cfg,
        &mut st,
        &json!({
            "target": "provider", "plugin": "provider-std", "provider": "anthropic",
            "model": "claude-sonnet-4-5", "id": "sonnet-default", "ok": false,
            "status": 400, "affinity_break": false, "failover_rebind": false,
            "clear_affinity": false, "session_key": "sk_fb", "route_model": "smart-coding",
            "first_user_hash": "h1", "now_ms": 1_500
        }),
        &env,
    );
    assert!(st.failures.is_empty());
    let r_still = route_step(&cfg, &mut st, &env, StepInput::new("sk_fb", 1_600, "h1"));
    assert_eq!(r_still["decision"]["status"], "affinity_hit");
    assert_eq!(r_still["decision"]["chosen_candidate"], "sonnet-default");

    // 候选 A 返回 502，网关顺延候选 B（opus-deep）成功接管并 failover_rebind = true
    record_with_env(
        &cfg,
        &mut st,
        &json!({
            "target": "provider", "plugin": "provider-std", "provider": "anthropic",
            "model": "claude-sonnet-4-5", "id": "sonnet-default", "ok": false,
            "status": 502, "affinity_break": true, "failover_rebind": false,
            "clear_affinity": false, "session_key": "sk_fb", "route_model": "smart-coding",
            "first_user_hash": "h1", "now_ms": 2_000
        }),
        &env,
    );
    record_with_env(
        &cfg,
        &mut st,
        &json!({
            "target": "provider", "plugin": "provider-std", "provider": "anthropic",
            "model": "claude-opus-4-6", "id": "opus-deep", "ok": true,
            "status": 200, "affinity_break": false, "failover_rebind": true,
            "clear_affinity": false, "session_key": "sk_fb", "route_model": "smart-coding",
            "first_user_hash": "h1", "now_ms": 2_100
        }),
        &env,
    );

    // 旧候选 A 恢复健康（ok = true）后，第 3 轮同会话仍稳定留在 B，绝不回切！
    record_with_env(
        &cfg,
        &mut st,
        &json!({
            "target": "provider", "plugin": "provider-std", "provider": "anthropic",
            "model": "claude-sonnet-4-5", "id": "sonnet-default", "ok": true
        }),
        &env,
    );
    let r3 = route_step(&cfg, &mut st, &env, StepInput::new("sk_fb", 3_000, "h1"));
    assert_eq!(r3["decision"]["status"], "affinity_hit");
    assert_eq!(r3["decision"]["chosen_candidate"], "opus-deep");
    assert_eq!(r3["candidates"][0]["id"], "opus-deep");
    assert_eq!(env.http_count(), 1, "不回切且不重新调决策");

    // clear_affinity = true 清除亲和，下一轮重新触发决策
    record_with_env(
        &cfg,
        &mut st,
        &json!({
            "target": "route", "ok": false, "affinity_break": true,
            "clear_affinity": true, "session_key": "sk_fb", "route_model": "smart-coding",
            "first_user_hash": "h1", "now_ms": 4_000
        }),
        &env,
    );
    let step1 = select_with_env(
        &cfg,
        &mut st,
        &json!({
            "op": "route", "model": "smart-coding", "protocol": "anthropic",
            "now_ms": 4_100, "session_key": "sk_fb", "first_user_hash": "h1",
            "has_images": false, "is_compact": false, "prompt_digest": null
        }),
        &env,
    );
    assert_eq!(step1["need_prompt_digest"], true);
}

#[test]
fn lru_small_capacity_fallback_and_default_64_shard_capacity_math() {
    // 退化只在容量严格小于分片数（64）时发生
    assert_eq!(active_shard_count(32), 1);
    assert_eq!(active_shard_count(63), 1);
    assert_eq!(active_shard_count(64), SHARD_COUNT_LARGE);
    assert_eq!(active_shard_count(10_000), SHARD_COUNT_LARGE);

    let sum_10k: usize = (0..SHARD_COUNT_LARGE)
        .map(|i| shard_capacity(10_000, i))
        .sum();
    assert_eq!(sum_10k, 10_000);

    // 小容量 32 在同一毫秒写入 40 个会话：最早 8 个精确淘汰，最近 32 个全部命中不误删
    let cfg = decision_settings("systemone", 32);
    let env = MockEnv::new();
    let mut st = State::default();
    for i in 0..40usize {
        env.push_jev_choice("opus-deep", 0.9, 50);
        let out = route_step(
            &cfg,
            &mut st,
            &env,
            StepInput::new(&format!("sk_{i:02}"), 5_000, "h"),
        );
        assert_eq!(out["decision"]["status"], "selected");
    }
    assert_eq!(env.http_count(), 40);

    // 最近 8 个全部命中亲和（0 新增外呼）
    for i in 32..40usize {
        let out = route_step(
            &cfg,
            &mut st,
            &env,
            StepInput::new(&format!("sk_{i:02}"), 5_001, "h"),
        );
        assert_eq!(
            out["decision"]["status"], "affinity_hit",
            "近期会话 sk_{i:02} 不得被误淘汰"
        );
    }
    assert_eq!(env.http_count(), 40);

    // 最早 8 个全部被淘汰，需要重新触发决策
    for i in 0..8usize {
        let step1 = select_with_env(
            &cfg,
            &mut st,
            &json!({
                "op": "route", "model": "smart-coding", "protocol": "anthropic",
                "now_ms": 5_002, "session_key": format!("sk_{i:02}"), "first_user_hash": "h",
                "has_images": false, "is_compact": false, "prompt_digest": null
            }),
            &env,
        );
        assert_eq!(
            step1["need_prompt_digest"], true,
            "最早会话 sk_{i:02} 必须已被淘汰"
        );
    }

    let status = select_with_env(
        &cfg,
        &mut st,
        &json!({"op": "status", "now_ms": 5_002}),
        &env,
    );
    assert_eq!(status["affinity"]["entries"], 32);
    assert_eq!(status["affinity"]["capacity"], 32);
    assert_eq!(status["affinity"]["created"], 40);
    assert_eq!(status["affinity"]["hits"], 8);
}

#[test]
fn quantiles_and_effective_timeout_exact_boundaries() {
    let cold: Vec<LatencySample> = (0..9)
        .map(|_| LatencySample {
            latency_ms: 80,
            failed: false,
        })
        .collect();
    assert_eq!(
        compute_effective_timeout_ms(&cold, 800),
        800,
        "冷启动 < 10 样本保持上限"
    );

    let fast12: Vec<LatencySample> = (0..12)
        .map(|_| LatencySample {
            latency_ms: 80,
            failed: false,
        })
        .collect();
    assert_eq!(quantiles_ms(&fast12), Some((80, 80)));
    assert_eq!(compute_effective_timeout_ms(&fast12, 800), 200);

    let mid10: Vec<LatencySample> = (0..10)
        .map(|_| LatencySample {
            latency_ms: 201,
            failed: false,
        })
        .collect();
    assert_eq!(compute_effective_timeout_ms(&mid10, 800), 302);

    let slow10: Vec<LatencySample> = (0..10)
        .map(|_| LatencySample {
            latency_ms: 600,
            failed: false,
        })
        .collect();
    assert_eq!(compute_effective_timeout_ms(&slow10, 800), 800);
}

#[test]
fn breaker_three_trip_conditions_and_half_open_probe_window_reset() {
    let cfg = decision_settings("systemone", 10_000);
    let dec = DecisionConfig::from_route(&cfg["routes"][0], &cfg).expect("cfg");

    // 条件 2（p50 > timeout_ms / 2）：10 样本中 5 慢不熔断、6 慢精准熔断
    let mut w = GroupLatencyWindow::default();
    for i in 0..10 {
        w.samples.push(LatencySample {
            latency_ms: if i < 5 { 80 } else { 500 },
            failed: false,
        });
    }
    assert!(!should_trip_breaker(&w, 800), "恰好一半慢未过半不熔断");
    w.samples[0].latency_ms = 500;
    assert!(should_trip_breaker(&w, 800), "6/10 慢即 p50=500 > 400 熔断");

    // 条件 3（失败占比 > 30%）：10 样本中 3 失败（30%）不熔断、4 失败（40%）熔断
    let mut wf = GroupLatencyWindow::default();
    for i in 0..10 {
        wf.samples.push(LatencySample {
            latency_ms: 80,
            failed: i < 3,
        });
    }
    assert!(!should_trip_breaker(&wf, 800), "30% 不大于 30% 不熔断");
    wf.samples[3].failed = true;
    assert!(should_trip_breaker(&wf, 800), "40% > 30% 熔断");

    // 条件 1 + 完整端到端熔断与半开探测清空旧窗口验证
    let env = MockEnv::new();
    let mut st = State::default();
    // 先注入 7 次成功 80ms，再注入 3 次超时触发连续 3 次失败（此时窗口 10 样本 3 失败，若再加 2 失败会 > 30%）
    // 改为先注入 7 次成功 80ms + 5 次连续失败（第 3 次失败即熔断，这里构造历史 4 失败/11 样本 > 30%）
    for i in 0..7usize {
        env.push_jev_choice("opus-deep", 0.9, 80);
        let _ = route_step(
            &cfg,
            &mut st,
            &env,
            StepInput::new(&format!("sk_ok_{i}"), 1_000 + i as u64, "h"),
        );
    }
    for i in 0..2usize {
        env.push_http(Err(PluginError::new("timeout", "t")));
        let r = route_step(
            &cfg,
            &mut st,
            &env,
            StepInput::new(&format!("sk_to1_{i}"), 2_000 + i as u64, "h"),
        );
        assert_eq!(r["decision"]["fallback_reason"], "timeout");
    }
    // 1 次成功清零连续失败，再 2 次超时使总失败达到 4/12 > 30% 触发窗口比例熔断
    env.push_jev_choice("opus-deep", 0.9, 80);
    let _ = route_step(&cfg, &mut st, &env, StepInput::new("sk_reset", 2_500, "h"));
    for i in 0..2usize {
        env.push_http(Err(PluginError::new("timeout", "t")));
        let _ = route_step(
            &cfg,
            &mut st,
            &env,
            StepInput::new(&format!("sk_to2_{i}"), 3_000 + i as u64, "h"),
        );
    }

    // 冷却期内 0ms 跳过
    let st_open = select_with_env(
        &cfg,
        &mut st,
        &json!({"op": "status", "now_ms": 10_000}),
        &env,
    );
    assert_eq!(st_open["groups"][0]["breaker_state"], "open");
    let calls_before = env.http_count();
    let skipped = route_step(
        &cfg,
        &mut st,
        &env,
        StepInput::new("sk_during_open", 10_000, "h"),
    );
    assert_eq!(skipped["decision"]["fallback_reason"], "breaker_open");
    assert_eq!(env.http_count(), calls_before, "冷却期 0 外呼");

    // 推进 30 秒后探测失败（仍慢 500ms > 400ms）→ 重入下一个 30s Open
    env.push_jev_choice("opus-deep", 0.9, 500);
    let _slow_probe = route_step(
        &cfg,
        &mut st,
        &env,
        StepInput::new("sk_probe_slow", 33_500, "h"),
    );
    assert_eq!(
        env.http_seen().last().expect("probe").2,
        dec.timeout_ms as u32,
        "半开探测必须使用配置上限 timeout_ms"
    );
    let st_reopen = select_with_env(
        &cfg,
        &mut st,
        &json!({"op": "status", "now_ms": 34_000}),
        &env,
    );
    assert_eq!(st_reopen["groups"][0]["breaker_state"], "open");

    // 再推进 30 秒，探测 80ms <= 400ms 成功 → 关闭熔断并清空旧高失败率窗口
    env.push_jev_choice("opus-deep", 0.9, 80);
    let recovered = route_step(
        &cfg,
        &mut st,
        &env,
        StepInput::new("sk_probe_ok", 64_000, "h"),
    );
    assert_eq!(recovered["decision"]["status"], "selected");
    let st_closed = select_with_env(
        &cfg,
        &mut st,
        &json!({"op": "status", "now_ms": 64_100}),
        &env,
    );
    assert_eq!(st_closed["groups"][0]["breaker_state"], "closed");
    assert_eq!(
        st_closed["groups"][0]["sample_count"], 1,
        "探测恢复必须清空旧窗口仅留本次成功样本"
    );

    // 紧接着的下一请求继续正常决策，绝不因历史 >30% 失败率二次误熔断
    env.push_jev_choice("sonnet-default", 0.9, 80);
    let next = route_step(
        &cfg,
        &mut st,
        &env,
        StepInput::new("sk_after_recover", 64_200, "h"),
    );
    assert_eq!(next["decision"]["status"], "selected");
    assert_eq!(next["decision"]["chosen_candidate"], "sonnet-default");
}

#[test]
fn protocol_systemone_and_openai_chat_validation_and_zero_raw_echo_log() {
    let env = MockEnv::new();
    let mut st = State::default();

    // 1. OpenAI 兼容协议成功，且单轮省略 first_user
    let oa_cfg = decision_settings("openai_chat", 10_000);
    env.push_openai_choice("opus-deep", 0.85, 70);
    let out = route_step(&oa_cfg, &mut st, &env, StepInput::new("sk_oa1", 1_000, "h"));
    assert_eq!(out["decision"]["status"], "selected");
    assert_eq!(out["decision"]["chosen_candidate"], "opus-deep");
    let (url, body, _) = env.http_seen().pop().expect("seen");
    assert_eq!(url, "https://decision.example.com/v1/chat/completions");
    let user_json: Value =
        serde_json::from_str(body["messages"][1]["content"].as_str().expect("user")).expect("json");
    assert!(
        user_json.get("first_user").is_none(),
        "单轮应省略空 first_user"
    );

    // 2. 非法 JSON 回显敏感探针词：回落 invalid_output，不刷熔断，告警日志零原文泄露
    let raw_echo = b"not json PROMPT_RAW_CHECK_9941".to_vec();
    env.push_http(Ok(HttpCallResult {
        status: 200,
        headers: json!([]),
        body: raw_echo,
        elapsed_ms: 40,
    }));
    let out_bad = route_step(
        &oa_cfg,
        &mut st,
        &env,
        StepInput::new("sk_bad1", 2_000, "h"),
    );
    assert_eq!(out_bad["decision"]["fallback_reason"], "invalid_output");
    assert!(
        env.logs()
            .iter()
            .all(|l| !l.contains("PROMPT_RAW_CHECK_9941")),
        "非法输出告警日志严禁回显原文：{:?}",
        env.logs()
    );

    // 3. 未知候选 ID、越界置信度、__none__、低置信度
    let jev_cfg = decision_settings("systemone", 10_000);
    env.push_jev_choice("unknown-model", 0.9, 40);
    assert_eq!(
        route_step(
            &jev_cfg,
            &mut st,
            &env,
            StepInput::new("sk_unk", 3_000, "h")
        )["decision"]["fallback_reason"],
        "invalid_output"
    );
    env.push_jev_choice("opus-deep", 1.5, 40);
    assert_eq!(
        route_step(
            &jev_cfg,
            &mut st,
            &env,
            StepInput::new("sk_oob", 3_100, "h")
        )["decision"]["fallback_reason"],
        "invalid_output"
    );
    env.push_jev_choice("__none__", 0.9, 40);
    assert_eq!(
        route_step(
            &jev_cfg,
            &mut st,
            &env,
            StepInput::new("sk_none", 3_200, "h")
        )["decision"]["fallback_reason"],
        "none_matched"
    );
    env.push_jev_choice("opus-deep", 0.3, 40);
    assert_eq!(
        route_step(
            &jev_cfg,
            &mut st,
            &env,
            StepInput::new("sk_low", 3_300, "h")
        )["decision"]["fallback_reason"],
        "low_confidence"
    );
}

#[test]
fn decision_timeout_does_not_poison_single_key_pool() {
    let cfg = decision_settings("systemone", 10_000);
    let env = MockEnv::new();
    let mut st = State::default();

    env.push_http(Err(PluginError::new("timeout", "deadline")));
    let r1 = route_step(&cfg, &mut st, &env, StepInput::new("sk_t1", 1_000, "h"));
    assert_eq!(r1["decision"]["fallback_reason"], "timeout");
    assert!(
        env.key_reports().is_empty(),
        "决策超时不得向 KeyPool 上报 transient-error：{:?}",
        env.key_reports()
    );

    // capability-denied 归为 host_not_granted，不刷熔断、不回报 KeyPool
    env.push_http(Err(PluginError::new("capability-denied", "host blocked")));
    let r2 = route_step(&cfg, &mut st, &env, StepInput::new("sk_t2", 1_100, "h"));
    assert_eq!(r2["decision"]["fallback_reason"], "host_not_granted");
    assert!(env.key_reports().is_empty());

    // 401 -> unauthorized; 瞬时 429 与 502 不拉黑 Key; 明确配额耗尽 429 才触发 quota-exhausted
    env.push_http(Ok(HttpCallResult {
        status: 401,
        headers: json!([]),
        body: Vec::new(),
        elapsed_ms: 20,
    }));
    let r3 = route_step(&cfg, &mut st, &env, StepInput::new("sk_t3", 1_200, "h"));
    assert_eq!(r3["decision"]["fallback_reason"], "key_unavailable");
    assert_eq!(env.key_reports().last().expect("rep").2, "unauthorized");
    let count_after_401 = env.key_reports().len();

    // 502 瞬时网关错：允许重试，绝不向 KeyPool 上报 transient-error
    env.push_http(Ok(HttpCallResult {
        status: 502,
        headers: json!([]),
        body: b"Bad Gateway".to_vec(),
        elapsed_ms: 30,
    }));
    let r_502 = route_step(&cfg, &mut st, &env, StepInput::new("sk_502", 1_250, "h"));
    assert_eq!(r_502["decision"]["fallback_reason"], "http_error");
    assert_eq!(
        env.key_reports().len(),
        count_after_401,
        "502 不得拉黑 KeyPool 中的 Key"
    );

    // 瞬时 RPM 429（无配额耗尽声明）：不拉黑 Key，降级原因 rate_limited
    env.push_http(Ok(HttpCallResult {
        status: 429,
        headers: json!([header("Retry-After", "5")]),
        body: br#"{"error":{"code":"rate_limit_exceeded","message":"RPM limit"}}"#.to_vec(),
        elapsed_ms: 20,
    }));
    let r_transient_429 = route_step(&cfg, &mut st, &env, StepInput::new("sk_t4a", 1_280, "h"));
    assert_eq!(
        r_transient_429["decision"]["fallback_reason"],
        "rate_limited"
    );
    assert_eq!(
        env.key_reports().len(),
        count_after_401,
        "瞬时 429 不得拉黑 KeyPool 中的 Key"
    );

    // 确认配额耗尽 429：才上报 quota-exhausted 触发冷却
    env.push_http(Ok(HttpCallResult {
        status: 429,
        headers: json!([header("Retry-After", "12")]),
        body: br#"{"error":{"code":"insufficient_quota","message":"You exceeded your current quota"}}"#.to_vec(),
        elapsed_ms: 20,
    }));
    let r4 = route_step(&cfg, &mut st, &env, StepInput::new("sk_t4", 1_300, "h"));
    assert_eq!(r4["decision"]["fallback_reason"], "key_unavailable");
    assert_eq!(env.key_reports().last().expect("rep").2, "quota-exhausted");
    assert_eq!(env.key_reports().last().expect("rep").3, Some(12_000));
}
