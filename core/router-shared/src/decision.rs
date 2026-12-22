//! 动态决策选路流程：会话亲和（Step A）、单候选免决策（Step B）、按需摘要与熔断短路（Step C）及外部决策调用（Step D）。

use std::collections::BTreeSet;

use serde_json::{Value, json};
use zenpie_plugins_kit::{header, retry_after_ms};

use crate::affinity::{BindOutcome, BindParams, StorageBackend};
use crate::breaker::{BreakerFeedback, CallPermit};
use crate::config::{DecisionConfig, ResolvedCandidate};
use crate::protocol::ParsedDecision;
use crate::routing::{
    PartitionParams, advance_route_cursor, is_candidate_healthy, partition_and_order_candidates,
    promote_to_front,
};
use crate::{DecisionEnv, State, affinity, breaker, protocol};

#[derive(Default)]
struct DecisionTrace<'a> {
    status: &'a str,
    affinity: Option<&'a str>,
    affinity_break_reason: Option<&'a str>,
    chosen_candidate: Option<&'a str>,
    confidence: Option<f64>,
    effective_timeout_ms: Option<u64>,
    latency_ms: u64,
    fallback_reason: Option<&'a str>,
}

fn build_decision_trace(t: &DecisionTrace<'_>) -> Value {
    let mut obj = serde_json::Map::new();
    obj.insert("status".into(), Value::String(t.status.to_string()));
    if let Some(a) = t.affinity {
        obj.insert("affinity".into(), Value::String(a.to_string()));
    }
    if let Some(r) = t.affinity_break_reason {
        obj.insert("affinity_break_reason".into(), Value::String(r.to_string()));
    }
    if let Some(c) = t.chosen_candidate {
        obj.insert("chosen_candidate".into(), Value::String(c.to_string()));
    }
    if let Some(conf) = t.confidence {
        obj.insert("confidence".into(), Value::from(conf));
    }
    if let Some(eff) = t.effective_timeout_ms {
        obj.insert("effective_timeout_ms".into(), Value::from(eff));
    }
    obj.insert("latency_ms".into(), Value::from(t.latency_ms));
    if let Some(fb) = t.fallback_reason {
        obj.insert("fallback_reason".into(), Value::String(fb.to_string()));
    }
    Value::Object(obj)
}

pub(crate) fn empty_route_response() -> Value {
    json!({
        "candidates": [],
        "decision": Value::Null,
    })
}

fn emit_resolved_response(
    ordered: &[ResolvedCandidate],
    route_allows_cross_zone: bool,
    route_allows_translation: bool,
    decision: Value,
) -> Value {
    let cands: Vec<Value> = ordered
        .iter()
        .map(|c| c.emit(route_allows_cross_zone, route_allows_translation, true))
        .collect();
    json!({
        "candidates": cands,
        "decision": decision,
    })
}

pub(crate) struct DecisionRouteInput<'a> {
    pub(crate) all_resolved: &'a [ResolvedCandidate],
    pub(crate) inbound_protocol: &'a str,
    pub(crate) translatable: &'a [String],
    pub(crate) route_name: &'a str,
    pub(crate) route_allows_cross_zone: bool,
    pub(crate) route_allows_translation: bool,
    pub(crate) strategy: &'a str,
    pub(crate) dec_cfg: &'a DecisionConfig,
}

struct DecisionRunCtx<'a> {
    compat_cands: &'a [ResolvedCandidate],
    route_name: &'a str,
    dec_cfg: &'a DecisionConfig,
    route_allows_cross_zone: bool,
    route_allows_translation: bool,
    session_key: &'a str,
    first_user_hash: &'a str,
    now_ms: u64,
    was_broken: bool,
    affinity_state_str: &'a str,
    break_reason: Option<&'a str>,
    eligible_keys: &'a BTreeSet<String>,
}

struct FallbackInfo<'a> {
    confidence: Option<f64>,
    effective_timeout_ms: Option<u64>,
    latency_ms: u64,
    reason: &'a str,
}

fn bind_and_resolve_winner<'a>(
    env: &impl StorageBackend,
    ctx: &DecisionRunCtx<'a>,
    picked: &'a ResolvedCandidate,
) -> &'a ResolvedCandidate {
    match affinity::bind_after_decision(
        env,
        &BindParams {
            session_key: ctx.session_key,
            route_group: ctx.route_name,
            candidate_id: &picked.id,
            candidate_key: &picked.key,
            first_user_hash: ctx.first_user_hash,
            total_capacity: ctx.dec_cfg.affinity_capacity,
            now_ms: ctx.now_ms,
            ttl_ms: ctx.dec_cfg.affinity_ttl_ms(),
            was_broken: ctx.was_broken,
            eligible_healthy_keys: ctx.eligible_keys,
        },
    ) {
        BindOutcome::BoundNew => picked,
        BindOutcome::AdoptedExisting { candidate_key, .. } => ctx
            .compat_cands
            .iter()
            .find(|c| c.key == candidate_key)
            .unwrap_or(picked),
    }
}

fn finalize_fallback(
    env: &impl StorageBackend,
    ctx: &DecisionRunCtx<'_>,
    default_first: &ResolvedCandidate,
    info: &FallbackInfo<'_>,
) -> Value {
    let final_cand = bind_and_resolve_winner(env, ctx, default_first);
    let ordered = promote_to_front(ctx.compat_cands, &final_cand.key);
    let trace = build_decision_trace(&DecisionTrace {
        status: "fallback",
        affinity: Some(ctx.affinity_state_str),
        affinity_break_reason: ctx.break_reason,
        chosen_candidate: Some(&final_cand.id),
        confidence: info.confidence,
        effective_timeout_ms: info.effective_timeout_ms,
        latency_ms: info.latency_ms,
        fallback_reason: Some(info.reason),
    });
    emit_resolved_response(
        &ordered,
        ctx.route_allows_cross_zone,
        ctx.route_allows_translation,
        trace,
    )
}

pub(crate) fn select_decision_route<E: DecisionEnv>(
    env: &E,
    state: &mut State,
    ctx: &Value,
    input: &DecisionRouteInput<'_>,
) -> Value {
    let DecisionRouteInput {
        all_resolved,
        inbound_protocol,
        translatable,
        route_name,
        route_allows_cross_zone,
        route_allows_translation,
        strategy,
        dec_cfg,
    } = *input;

    let now_ms = ctx.get("now_ms").and_then(Value::as_u64).unwrap_or(0);
    let session_key = ctx
        .get("session_key")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let first_user_hash = ctx
        .get("first_user_hash")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let has_images = ctx
        .get("has_images")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let is_compact = ctx
        .get("is_compact")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let has_prompt_digest = ctx.get("prompt_digest").is_some_and(|v| v.is_object());

    let compat_cands = partition_and_order_candidates(
        &PartitionParams {
            all_resolved,
            inbound_protocol,
            translatable,
            route_allows_translation,
            require_images: has_images,
            preserve_order: false,
            strategy,
            route_name,
            advance_cursor: false,
        },
        state,
    );
    if compat_cands.is_empty() {
        return empty_route_response();
    }

    let healthy_compat: Vec<ResolvedCandidate> = compat_cands
        .iter()
        .filter(|c| is_candidate_healthy(state, &c.key))
        .cloned()
        .collect();
    let eligible: Vec<ResolvedCandidate> = if healthy_compat.is_empty() {
        compat_cands.clone()
    } else {
        healthy_compat
    };
    let eligible_keys: BTreeSet<String> = eligible.iter().map(|c| c.key.clone()).collect();

    // Step A: 只读查会话亲和记录（Step 1 未命中时绝不提前修改记录，留给 Step 2 准确记录 broken/created）
    let mut break_reason: Option<&'static str> = None;
    if let Some(rec) = affinity::lookup(env, session_key, dec_cfg.affinity_capacity, now_ms)
        && rec.route_group == route_name
    {
        let exists_in_route = all_resolved.iter().any(|c| c.key == rec.candidate_key);
        let healthy = is_candidate_healthy(state, &rec.candidate_key);
        if !exists_in_route || !healthy {
            break_reason = Some("target_unhealthy");
        } else if let Some(matched) = compat_cands.iter().find(|c| c.key == rec.candidate_key) {
            let compacted = is_compact
                || (!rec.first_user_hash.is_empty() && rec.first_user_hash != first_user_hash);
            if compacted {
                break_reason = Some("context_compacted");
            } else {
                // 亲和命中（最短路径）：0 摘要、0 外呼、顺延 60 分钟滑动 TTL
                let _ = affinity::touch_hit(
                    env,
                    session_key,
                    &matched.key,
                    dec_cfg.affinity_capacity,
                    now_ms,
                    dec_cfg.affinity_ttl_ms(),
                );
                let ordered = promote_to_front(&compat_cands, &matched.key);
                advance_route_cursor(state, strategy, route_name);
                let trace = build_decision_trace(&DecisionTrace {
                    status: "affinity_hit",
                    affinity: Some("hit"),
                    chosen_candidate: Some(&matched.id),
                    ..DecisionTrace::default()
                });
                return emit_resolved_response(
                    &ordered,
                    route_allows_cross_zone,
                    route_allows_translation,
                    trace,
                );
            }
        } else {
            break_reason = Some("capability_mismatch");
        }
    }

    let was_broken = break_reason.is_some();
    let affinity_state_str = if was_broken { "broken" } else { "created" };
    let run_ctx = DecisionRunCtx {
        compat_cands: &compat_cands,
        route_name,
        dec_cfg,
        route_allows_cross_zone,
        route_allows_translation,
        session_key,
        first_user_hash,
        now_ms,
        was_broken,
        affinity_state_str,
        break_reason,
        eligible_keys: &eligible_keys,
    };

    // Step B: 过滤后仅剩 1 个可用候选 → 直接选用并写入亲和，0 摘要、0 外呼
    if eligible.len() == 1 {
        let only = &eligible[0];
        let _ = affinity::bind_after_decision(
            env,
            &BindParams {
                session_key,
                route_group: route_name,
                candidate_id: &only.id,
                candidate_key: &only.key,
                first_user_hash,
                total_capacity: dec_cfg.affinity_capacity,
                now_ms,
                ttl_ms: dec_cfg.affinity_ttl_ms(),
                was_broken,
                eligible_healthy_keys: &eligible_keys,
            },
        );
        let ordered = promote_to_front(&compat_cands, &only.key);
        advance_route_cursor(state, strategy, route_name);
        let trace = build_decision_trace(&DecisionTrace {
            status: "single_candidate",
            affinity: Some(affinity_state_str),
            affinity_break_reason: break_reason,
            chosen_candidate: Some(&only.id),
            ..DecisionTrace::default()
        });
        return emit_resolved_response(
            &ordered,
            route_allows_cross_zone,
            route_allows_translation,
            trace,
        );
    }

    if !has_prompt_digest {
        if breaker::is_open_readonly(env, route_name, now_ms) {
            advance_route_cursor(state, strategy, route_name);
            return finalize_fallback(
                env,
                &run_ctx,
                &eligible[0],
                &FallbackInfo {
                    confidence: None,
                    effective_timeout_ms: None,
                    latency_ms: 0,
                    reason: "breaker_open",
                },
            );
        }
        return json!({"need_prompt_digest": true});
    }

    advance_route_cursor(state, strategy, route_name);

    // Step D: Step 2（已拿到脱敏 prompt_digest，申请熔断器单探测/常规许可并调用决策后端）
    let permit = breaker::acquire_call_slot(env, route_name, dec_cfg, now_ms);
    let (eff_timeout_ms, is_probe) = match permit {
        CallPermit::SkipBreakerOpen => {
            return finalize_fallback(
                env,
                &run_ctx,
                &eligible[0],
                &FallbackInfo {
                    confidence: None,
                    effective_timeout_ms: None,
                    latency_ms: 0,
                    reason: "breaker_open",
                },
            );
        }
        CallPermit::Normal {
            effective_timeout_ms,
        } => (effective_timeout_ms, false),
        CallPermit::Probe {
            effective_timeout_ms,
        } => (effective_timeout_ms, true),
    };

    let default_first = &eligible[0];

    let Some(kind) = dec_cfg.kind else {
        breaker::record_feedback(
            env,
            route_name,
            dec_cfg,
            now_ms,
            is_probe,
            BreakerFeedback::NoSampleReleaseProbe,
        );
        return finalize_fallback(
            env,
            &run_ctx,
            default_first,
            &FallbackInfo {
                confidence: None,
                effective_timeout_ms: Some(eff_timeout_ms),
                latency_ms: 0,
                reason: "invalid_output",
            },
        );
    };

    if dec_cfg.base_url.is_empty() || dec_cfg.model.is_empty() {
        breaker::record_feedback(
            env,
            route_name,
            dec_cfg,
            now_ms,
            is_probe,
            BreakerFeedback::NoSampleReleaseProbe,
        );
        return finalize_fallback(
            env,
            &run_ctx,
            default_first,
            &FallbackInfo {
                confidence: None,
                effective_timeout_ms: Some(eff_timeout_ms),
                latency_ms: 0,
                reason: "invalid_output",
            },
        );
    }

    let (key_id, secret) = if dec_cfg.pool.is_empty() {
        breaker::record_feedback(
            env,
            route_name,
            dec_cfg,
            now_ms,
            is_probe,
            BreakerFeedback::NoSampleReleaseProbe,
        );
        return finalize_fallback(
            env,
            &run_ctx,
            default_first,
            &FallbackInfo {
                confidence: None,
                effective_timeout_ms: Some(eff_timeout_ms),
                latency_ms: 0,
                reason: "key_unavailable",
            },
        );
    } else {
        match env.keypool_acquire(&dec_cfg.pool) {
            Ok(pair) => pair,
            Err(_) => {
                breaker::record_feedback(
                    env,
                    route_name,
                    dec_cfg,
                    now_ms,
                    is_probe,
                    BreakerFeedback::NoSampleReleaseProbe,
                );
                return finalize_fallback(
                    env,
                    &run_ctx,
                    default_first,
                    &FallbackInfo {
                        confidence: None,
                        effective_timeout_ms: Some(eff_timeout_ms),
                        latency_ms: 0,
                        reason: "key_unavailable",
                    },
                );
            }
        }
    };

    let (url, req_body) = protocol::build_request(kind, dec_cfg, ctx, &eligible);
    let headers = vec![
        header("authorization", &format!("Bearer {secret}")),
        header("content-type", "application/json"),
        header("accept", "application/json"),
    ];

    let http_res = env.http_post_json(&url, headers, &req_body, eff_timeout_ms as u32);
    match http_res {
        Err(e) if e.code == "timeout" => {
            // 超时按触发阈值计入熔断窗口，且绝不向 KeyPool 上报 transient-error（防单 Key 池被冻结 15s）
            breaker::record_feedback(
                env,
                route_name,
                dec_cfg,
                now_ms,
                is_probe,
                BreakerFeedback::FailureLatency(eff_timeout_ms),
            );
            finalize_fallback(
                env,
                &run_ctx,
                default_first,
                &FallbackInfo {
                    confidence: None,
                    effective_timeout_ms: Some(eff_timeout_ms),
                    latency_ms: eff_timeout_ms,
                    reason: "timeout",
                },
            )
        }
        Err(e) if e.code == "capability-denied" => {
            // 域名未授权：未发请求，不刷熔断、不回报 KeyPool
            breaker::record_feedback(
                env,
                route_name,
                dec_cfg,
                now_ms,
                is_probe,
                BreakerFeedback::NoSampleReleaseProbe,
            );
            finalize_fallback(
                env,
                &run_ctx,
                default_first,
                &FallbackInfo {
                    confidence: None,
                    effective_timeout_ms: Some(eff_timeout_ms),
                    latency_ms: 0,
                    reason: "host_not_granted",
                },
            )
        }
        Err(_) => {
            breaker::record_feedback(
                env,
                route_name,
                dec_cfg,
                now_ms,
                is_probe,
                BreakerFeedback::FailureLatency(eff_timeout_ms),
            );
            finalize_fallback(
                env,
                &run_ctx,
                default_first,
                &FallbackInfo {
                    confidence: None,
                    effective_timeout_ms: Some(eff_timeout_ms),
                    latency_ms: 0,
                    reason: "http_error",
                },
            )
        }
        Ok(res) if res.status == 401 || res.status == 403 => {
            breaker::record_feedback(
                env,
                route_name,
                dec_cfg,
                now_ms,
                is_probe,
                BreakerFeedback::NoSampleReleaseProbe,
            );
            env.keypool_report(&dec_cfg.pool, &key_id, "unauthorized", None);
            finalize_fallback(
                env,
                &run_ctx,
                default_first,
                &FallbackInfo {
                    confidence: None,
                    effective_timeout_ms: Some(eff_timeout_ms),
                    latency_ms: res.elapsed_ms,
                    reason: "key_unavailable",
                },
            )
        }
        Ok(res) if res.status == 402 => {
            breaker::record_feedback(
                env,
                route_name,
                dec_cfg,
                now_ms,
                is_probe,
                BreakerFeedback::NoSampleReleaseProbe,
            );
            env.keypool_report(
                &dec_cfg.pool,
                &key_id,
                "quota-exhausted",
                retry_after_ms(&res.headers),
            );
            finalize_fallback(
                env,
                &run_ctx,
                default_first,
                &FallbackInfo {
                    confidence: None,
                    effective_timeout_ms: Some(eff_timeout_ms),
                    latency_ms: res.elapsed_ms,
                    reason: "key_unavailable",
                },
            )
        }
        Ok(res) if res.status == 429 => {
            breaker::record_feedback(
                env,
                route_name,
                dec_cfg,
                now_ms,
                is_probe,
                BreakerFeedback::NoSampleReleaseProbe,
            );
            let confirmed_quota = serde_json::from_slice::<Value>(&res.body)
                .map(|v| zenpie_plugins_kit::is_confirmed_quota_exhaustion(&v))
                .unwrap_or_else(|_| {
                    zenpie_plugins_kit::is_confirmed_quota_exhaustion_text(
                        &String::from_utf8_lossy(&res.body),
                    )
                });
            let reason = if confirmed_quota {
                env.keypool_report(
                    &dec_cfg.pool,
                    &key_id,
                    "quota-exhausted",
                    retry_after_ms(&res.headers),
                );
                "key_unavailable"
            } else {
                "rate_limited"
            };
            finalize_fallback(
                env,
                &run_ctx,
                default_first,
                &FallbackInfo {
                    confidence: None,
                    effective_timeout_ms: Some(eff_timeout_ms),
                    latency_ms: res.elapsed_ms,
                    reason,
                },
            )
        }
        Ok(res) if res.status >= 500 => {
            // 502/503/504 等上游 5xx 只计入熔断器，绝不拉黑 KeyPool 中的 Key（允许直接重试）
            breaker::record_feedback(
                env,
                route_name,
                dec_cfg,
                now_ms,
                is_probe,
                BreakerFeedback::FailureLatency(res.elapsed_ms),
            );
            finalize_fallback(
                env,
                &run_ctx,
                default_first,
                &FallbackInfo {
                    confidence: None,
                    effective_timeout_ms: Some(eff_timeout_ms),
                    latency_ms: res.elapsed_ms,
                    reason: "http_error",
                },
            )
        }
        Ok(res) if !(200..300).contains(&res.status) => {
            breaker::record_feedback(
                env,
                route_name,
                dec_cfg,
                now_ms,
                is_probe,
                BreakerFeedback::NoSampleReleaseProbe,
            );
            env.keypool_report(&dec_cfg.pool, &key_id, "ok", None);
            finalize_fallback(
                env,
                &run_ctx,
                default_first,
                &FallbackInfo {
                    confidence: None,
                    effective_timeout_ms: Some(eff_timeout_ms),
                    latency_ms: res.elapsed_ms,
                    reason: "http_error",
                },
            )
        }
        Ok(res) => {
            env.keypool_report(&dec_cfg.pool, &key_id, "ok", None);
            let valid_ids: BTreeSet<&str> = eligible.iter().map(|c| c.id.as_str()).collect();
            match protocol::parse_response(kind, &res.body, &valid_ids) {
                ParsedDecision::Choice {
                    candidate_id,
                    confidence,
                } if confidence >= dec_cfg.min_confidence => {
                    breaker::record_feedback(
                        env,
                        route_name,
                        dec_cfg,
                        now_ms,
                        is_probe,
                        BreakerFeedback::SuccessLatency(res.elapsed_ms),
                    );
                    let picked = eligible
                        .iter()
                        .find(|c| c.id == candidate_id)
                        .unwrap_or(default_first);
                    let final_cand = bind_and_resolve_winner(env, &run_ctx, picked);
                    let ordered = promote_to_front(&compat_cands, &final_cand.key);
                    let trace = build_decision_trace(&DecisionTrace {
                        status: "selected",
                        affinity: Some(affinity_state_str),
                        affinity_break_reason: break_reason,
                        chosen_candidate: Some(&final_cand.id),
                        confidence: Some(confidence),
                        effective_timeout_ms: Some(eff_timeout_ms),
                        latency_ms: res.elapsed_ms,
                        fallback_reason: None,
                    });
                    emit_resolved_response(
                        &ordered,
                        route_allows_cross_zone,
                        route_allows_translation,
                        trace,
                    )
                }
                ParsedDecision::Choice { confidence, .. } => {
                    breaker::record_feedback(
                        env,
                        route_name,
                        dec_cfg,
                        now_ms,
                        is_probe,
                        BreakerFeedback::SuccessLatency(res.elapsed_ms),
                    );
                    finalize_fallback(
                        env,
                        &run_ctx,
                        default_first,
                        &FallbackInfo {
                            confidence: Some(confidence),
                            effective_timeout_ms: Some(eff_timeout_ms),
                            latency_ms: res.elapsed_ms,
                            reason: "low_confidence",
                        },
                    )
                }
                ParsedDecision::NoneMatched { confidence } => {
                    breaker::record_feedback(
                        env,
                        route_name,
                        dec_cfg,
                        now_ms,
                        is_probe,
                        BreakerFeedback::SuccessLatency(res.elapsed_ms),
                    );
                    finalize_fallback(
                        env,
                        &run_ctx,
                        default_first,
                        &FallbackInfo {
                            confidence: Some(confidence),
                            effective_timeout_ms: Some(eff_timeout_ms),
                            latency_ms: res.elapsed_ms,
                            reason: "none_matched",
                        },
                    )
                }
                ParsedDecision::InvalidOutput(reason_code) => {
                    // 仅记结构化元数据，绝不回显响应体或提问原文
                    env.log_warn(&format!(
                        "router-core 决策响应校验未通过：route={route_name} kind={} reason={reason_code} body_bytes={}",
                        kind.as_str(),
                        res.body.len()
                    ));
                    breaker::record_feedback(
                        env,
                        route_name,
                        dec_cfg,
                        now_ms,
                        is_probe,
                        BreakerFeedback::InvalidOutput,
                    );
                    finalize_fallback(
                        env,
                        &run_ctx,
                        default_first,
                        &FallbackInfo {
                            confidence: None,
                            effective_timeout_ms: Some(eff_timeout_ms),
                            latency_ms: res.elapsed_ms,
                            reason: "invalid_output",
                        },
                    )
                }
            }
        }
    }
}
