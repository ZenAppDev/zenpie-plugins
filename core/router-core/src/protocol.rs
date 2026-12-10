//! Jev 原生协议（`systemone`）与 OpenAI 兼容聊天协议（`openai_chat`）请求构造及严格闭合集校验。

use std::collections::BTreeSet;

use serde_json::{Map, Value, json};
use zenpie_plugins_kit::join_url;

use crate::config::{DecisionConfig, DecisionKind, NONE_SENTINEL, ResolvedCandidate};

/// 决策响应解析结果。
#[derive(Debug, Clone, PartialEq)]
pub enum ParsedDecision {
    /// 命中某个合法候选 ID 与合法置信度（`0.0..=1.0`）。
    Choice {
        candidate_id: String,
        confidence: f64,
    },
    /// 明确选择 `"__none__"`（退回默认顺序）。
    NoneMatched { confidence: f64 },
    /// 响应非法（仅携带结构化原因码，严禁携带响应原文防提问回显泄密）。
    InvalidOutput(&'static str),
}

/// 构造共享 `state` 载荷：空 `first_user` 时省略该键，避免干扰判定模型。
pub fn build_state_payload(ctx: &Value) -> Value {
    let digest = ctx.get("prompt_digest").unwrap_or(&Value::Null);
    let mut state = Map::new();
    state.insert(
        "protocol".to_string(),
        Value::String(
            ctx.get("protocol")
                .and_then(Value::as_str)
                .unwrap_or("openai")
                .to_string(),
        ),
    );
    state.insert(
        "agent".to_string(),
        ctx.get("agent").cloned().unwrap_or(Value::Null),
    );
    state.insert(
        "has_images".to_string(),
        Value::Bool(
            ctx.get("has_images")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        ),
    );
    state.insert(
        "input_chars".to_string(),
        Value::from(
            digest
                .get("input_chars")
                .and_then(Value::as_u64)
                .unwrap_or(0),
        ),
    );
    if let Some(first) = digest
        .get("first_user")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        state.insert("first_user".to_string(), Value::String(first.to_string()));
    }
    state.insert(
        "last_user".to_string(),
        Value::String(
            digest
                .get("last_user")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
        ),
    );
    Value::Object(state)
}

/// 构造外部决策请求 `(url, request_body)`。
pub fn build_request(
    kind: DecisionKind,
    cfg: &DecisionConfig,
    ctx: &Value,
    eligible: &[ResolvedCandidate],
) -> (String, Value) {
    let state = build_state_payload(ctx);
    match kind {
        DecisionKind::SystemOne => {
            let url = join_url(&cfg.base_url, "systemone");
            let mut instructions =
                "根据 state 挑选最合适的一个候选 id；若都不明确匹配则选 __none__。".to_string();
            if let Some(extra) = &cfg.instructions {
                instructions.push('\n');
                instructions.push_str(extra);
            }
            let mut criteria = Map::new();
            for c in eligible {
                criteria.insert(c.id.clone(), Value::String(c.description.clone()));
            }
            criteria.insert(
                NONE_SENTINEL.to_string(),
                Value::String("以上都不明确匹配，按模型路线的默认备用顺序执行".to_string()),
            );
            let body = json!({
                "model": cfg.model,
                "state": state,
                "questions": {
                    "candidate": {
                        "type": "choice",
                        "instructions": instructions,
                        "criteria": Value::Object(criteria),
                    }
                }
            });
            (url, body)
        }
        DecisionKind::OpenAiChat => {
            let url = join_url(&cfg.base_url, "chat/completions");
            let mut allowed: Vec<&str> = eligible.iter().map(|c| c.id.as_str()).collect();
            allowed.push(NONE_SENTINEL);
            let allowed_json = serde_json::to_string(&allowed).unwrap_or_else(|_| "[]".into());
            let cand_desc = eligible
                .iter()
                .map(|c| format!("{}={}", c.id, c.description))
                .collect::<Vec<_>>()
                .join("；");
            let mut system_prompt = format!(
                "角色：路由选择器。只能从 {allowed_json} 中选一个写入 candidate，并给出 0 到 1 的 confidence，仅输出 JSON。\n候选说明：{cand_desc}。"
            );
            if let Some(extra) = &cfg.instructions {
                system_prompt.push_str("\n补充要求：");
                system_prompt.push_str(extra);
            }
            let user_content = serde_json::to_string(&state).unwrap_or_else(|_| "{}".into());
            let body = json!({
                "model": cfg.model,
                "stream": false,
                "temperature": 0,
                "max_tokens": 64,
                "response_format": { "type": "json_object" },
                "messages": [
                    { "role": "system", "content": system_prompt },
                    { "role": "user", "content": user_content }
                ]
            });
            (url, body)
        }
    }
}

fn valid_prob(v: f64) -> bool {
    v.is_finite() && (0.0..=1.0).contains(&v)
}

/// 解析 Jev `systemone` 响应。
pub fn parse_systemone_response(raw_body: &[u8], valid_ids: &BTreeSet<&str>) -> ParsedDecision {
    let Ok(v) = serde_json::from_slice::<Value>(raw_body) else {
        return ParsedDecision::InvalidOutput("body_not_json");
    };
    let Some(ans) = v.pointer("/answers/candidate").and_then(Value::as_object) else {
        return ParsedDecision::InvalidOutput("missing_answers_candidate");
    };
    let Some(choice) = ans
        .get("choice")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return ParsedDecision::InvalidOutput("missing_choice");
    };
    if choice != NONE_SENTINEL && !valid_ids.contains(choice) {
        return ParsedDecision::InvalidOutput("unknown_candidate");
    }
    if let Some(probs) = ans.get("probabilities") {
        let Some(map) = probs.as_object() else {
            return ParsedDecision::InvalidOutput("probabilities_not_object");
        };
        for val in map.values() {
            let Some(p) = val.as_f64() else {
                return ParsedDecision::InvalidOutput("probability_not_number");
            };
            if !valid_prob(p) {
                return ParsedDecision::InvalidOutput("probability_out_of_bounds");
            }
        }
    }
    let confidence = ans
        .get("probabilities")
        .and_then(|p| p.get(choice))
        .and_then(Value::as_f64)
        .or_else(|| ans.get("confidence").and_then(Value::as_f64));
    let Some(conf) = confidence else {
        return ParsedDecision::InvalidOutput("missing_confidence");
    };
    if !valid_prob(conf) {
        return ParsedDecision::InvalidOutput("invalid_confidence");
    }
    if choice == NONE_SENTINEL {
        ParsedDecision::NoneMatched { confidence: conf }
    } else {
        ParsedDecision::Choice {
            candidate_id: choice.to_string(),
            confidence: conf,
        }
    }
}

/// 解析 OpenAI 兼容 `/chat/completions` 响应。
pub fn parse_openai_chat_response(raw_body: &[u8], valid_ids: &BTreeSet<&str>) -> ParsedDecision {
    let Ok(v) = serde_json::from_slice::<Value>(raw_body) else {
        return ParsedDecision::InvalidOutput("body_not_json");
    };
    let Some(content) = v
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)
    else {
        return ParsedDecision::InvalidOutput("missing_message_content");
    };
    let Ok(Value::Object(inner)) = serde_json::from_str::<Value>(content.trim()) else {
        return ParsedDecision::InvalidOutput("content_not_json_object");
    };
    let Some(choice) = inner
        .get("candidate")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return ParsedDecision::InvalidOutput("missing_candidate");
    };
    if choice != NONE_SENTINEL && !valid_ids.contains(choice) {
        return ParsedDecision::InvalidOutput("unknown_candidate");
    }
    let Some(conf) = inner.get("confidence").and_then(Value::as_f64) else {
        return ParsedDecision::InvalidOutput("missing_confidence");
    };
    if !valid_prob(conf) {
        return ParsedDecision::InvalidOutput("invalid_confidence");
    }
    if choice == NONE_SENTINEL {
        ParsedDecision::NoneMatched { confidence: conf }
    } else {
        ParsedDecision::Choice {
            candidate_id: choice.to_string(),
            confidence: conf,
        }
    }
}

/// 按协议类型解析响应。
pub fn parse_response(
    kind: DecisionKind,
    raw_body: &[u8],
    valid_ids: &BTreeSet<&str>,
) -> ParsedDecision {
    match kind {
        DecisionKind::SystemOne => parse_systemone_response(raw_body, valid_ids),
        DecisionKind::OpenAiChat => parse_openai_chat_response(raw_body, valid_ids),
    }
}
