//! 思考强度：目录档位、原生字段 / 提示词预算的选择，以及 `<thinking>` 拆分。

use serde_json::{Map, Value, json};

use crate::translate::aggregate_eventstream_to_anthropic_json;
use crate::translate::thinking::{Piece, ThinkParser};
use crate::{build_kiro_request, catalog_models};
use crate::{encode_event_frame, native_efforts};

/// `ListAvailableModels` 里 Claude 自适应模型的 schema（取自真实返回，略去 `max_tokens`）。
fn adaptive_schema(types: &[&str], levels: &[&str], default: &str) -> Value {
    json!({
        "type": "object",
        "properties": {
            "thinking": { "type": "object", "properties": {
                "type": { "type": "string", "enum": types },
                "display": { "type": "string", "enum": ["summarized", "omitted"] }
            }, "required": ["type"] },
            "output_config": { "type": "object", "properties": { "effort": { "type": "string", "enum": levels, "default": default } } }
        }
    })
}

fn reasoning_schema(effort: Value) -> Value {
    json!({
        "type": "object",
        "properties": { "reasoning": { "type": "object", "properties": { "effort": effort } } },
        "additionalProperties": false
    })
}

const FIVE: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

fn listing() -> Value {
    json!({ "models": [
        { "modelId": "claude-opus-5.5", "additionalModelRequestFieldsSchema": adaptive_schema(&["adaptive"], &FIVE, "medium") },
        { "modelId": "claude-haiku-5.5", "additionalModelRequestFieldsSchema": adaptive_schema(&["adaptive", "disabled"], &FIVE, "high") },
        { "modelId": "claude-opus-4.6", "additionalModelRequestFieldsSchema": adaptive_schema(&["adaptive", "disabled"], &["low", "medium", "high", "max"], "high") },
        { "modelId": "claude-sonnet-4.5", "additionalModelRequestFieldsSchema": null },
        { "modelId": "gpt-5.6-luna", "additionalModelRequestFieldsSchema": reasoning_schema(json!({ "type": "string", "enum": ["none", "low", "medium", "high", "xhigh", "max"], "default": "high" })) },
        { "modelId": "amazon-ergo", "additionalModelRequestFieldsSchema": reasoning_schema(json!({ "type": "string", "pattern": "^(low|medium|high|xhigh|max)$", "default": "medium" })) },
        { "modelId": "deepseek-3.2", "additionalModelRequestFieldsSchema": null },
        { "modelId": "auto", "additionalModelRequestFieldsSchema": null }
    ]})
}

struct Sent {
    fields: Option<Value>,
    said: String,
    think_tags: bool,
}

fn send(model: &str, extra: Value) -> Sent {
    let mut req = json!({
        "model": model,
        "system": "SESSION",
        "messages": [{ "role": "user", "content": "q" }],
    });
    for (k, v) in extra.as_object().unwrap() {
        req[k] = v.clone();
    }
    let natives = native_efforts(&listing());
    let prepared =
        build_kiro_request(&serde_json::to_vec(&req).unwrap(), None, "c", &natives).expect("build");
    let body: Value = serde_json::from_slice(&prepared.body).unwrap();
    let state = &body["conversationState"];
    let mut said: Vec<String> = state["history"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| {
            e.pointer("/userInputMessage/content")
                .or_else(|| e.pointer("/assistantResponseMessage/content"))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect();
    said.push(
        state["currentMessage"]["userInputMessage"]["content"]
            .as_str()
            .unwrap_or_default()
            .to_string(),
    );
    Sent {
        fields: body.get("additionalModelRequestFields").cloned(),
        said: said.join("\n"),
        think_tags: prepared.think_tags,
    }
}

fn efforts_of(models: &[Value], id: &str) -> Value {
    models
        .iter()
        .find(|m| m["id"] == id)
        .map(|m| m.get("reasoning_efforts").cloned().unwrap_or(Value::Null))
        .expect("model listed")
}

#[test]
fn catalog_levels_follow_the_model_schema() {
    let models = catalog_models(&listing(), None);
    let five = json!(FIVE);
    assert_eq!(efforts_of(&models, "claude-opus-5.5"), five);
    assert_eq!(
        efforts_of(&models, "claude-opus-4.6"),
        json!(["low", "medium", "high", "max"])
    );
    assert_eq!(efforts_of(&models, "claude-sonnet-4.5"), five);
    assert_eq!(efforts_of(&models, "auto"), five);
    assert_eq!(efforts_of(&models, "amazon-ergo"), five);
    assert_eq!(
        efforts_of(&models, "gpt-5.6-luna"),
        json!(["none", "low", "medium", "high", "xhigh", "max"])
    );
    let find = |id: &str| models.iter().find(|m| m["id"] == id).unwrap();
    assert_eq!(
        find("claude-opus-5.5")["default_reasoning_effort"],
        "medium"
    );
    assert_eq!(find("gpt-5.6-luna")["default_reasoning_effort"], "high");
    assert!(
        find("claude-sonnet-4.5")
            .get("default_reasoning_effort")
            .is_none()
    );
    let deepseek = find("deepseek-3.2");
    assert!(deepseek.get("reasoning_efforts").is_none());
    assert_eq!(deepseek["capabilities"]["reasoning"], false);
}

#[test]
fn adaptive_model_gets_each_level_as_a_field_without_budget() {
    for effort in FIVE {
        let sent = send(
            "claude-opus-5.5",
            json!({ "thinking": { "type": "adaptive" }, "output_config": { "effort": effort } }),
        );
        assert_eq!(
            sent.fields,
            Some(
                json!({ "thinking": { "type": "adaptive" }, "output_config": { "effort": effort } })
            )
        );
        assert!(!sent.said.contains("thinking_mode"));
        assert!(!sent.think_tags);
    }
    // display 原样转发；未给档位时只开思考，用模型默认档位
    let shown = send(
        "claude-opus-5.5",
        json!({ "thinking": { "type": "adaptive", "display": "summarized" } }),
    );
    assert_eq!(
        shown.fields,
        Some(json!({ "thinking": { "type": "adaptive", "display": "summarized" } }))
    );
    // 档位不在 schema 里：退回提示词预算
    let odd = send(
        "claude-opus-4.6",
        json!({ "thinking": { "type": "adaptive" }, "output_config": { "effort": "xhigh" } }),
    );
    assert_eq!(odd.fields, None);
    assert!(
        odd.said
            .contains("<max_thinking_length>50000</max_thinking_length>")
    );
}

#[test]
fn schemaless_claude_gets_a_prompt_budget_before_the_system_prompt() {
    let cases = [
        (json!({ "type": "adaptive" }), Some("low"), 10_000),
        (json!({ "type": "adaptive" }), Some("medium"), 20_000),
        (json!({ "type": "adaptive" }), Some("high"), 30_000),
        (json!({ "type": "adaptive" }), Some("xhigh"), 50_000),
        (
            json!({ "type": "enabled", "budget_tokens": 12_345 }),
            None,
            12_345,
        ),
        (json!({ "type": "enabled" }), None, 20_000),
    ];
    for (thinking, effort, budget) in cases {
        let mut extra = json!({ "thinking": thinking });
        if let Some(e) = effort {
            extra["output_config"] = json!({ "effort": e });
        }
        let sent = send("claude-sonnet-4.5", extra);
        assert_eq!(sent.fields, None);
        assert!(sent.think_tags);
        assert!(sent.said.starts_with(&format!(
            "<thinking_mode>enabled</thinking_mode><max_thinking_length>{budget}</max_thinking_length>\nSESSION"
        )));
    }
}

#[test]
fn effort_without_thinking_on_sends_no_thinking() {
    for model in ["claude-opus-5.5", "claude-haiku-5.5", "claude-sonnet-4.5"] {
        for thinking in [
            Value::Null,
            json!({ "type": "disabled" }),
            json!({ "type": "between_tools" }),
        ] {
            let off = !thinking.is_null();
            let mut extra = json!({ "output_config": { "effort": "high" } });
            if off {
                extra["thinking"] = thinking;
            }
            let sent = send(model, extra);
            // 只有 schema 允许 disabled 的模型才显式关闭；其余不发任何思考字段
            let expected = (off && model == "claude-haiku-5.5")
                .then(|| json!({ "thinking": { "type": "disabled" } }));
            assert_eq!(sent.fields, expected, "{model}");
            assert!(!sent.said.contains("thinking_mode"), "{model}");
            assert!(!sent.think_tags);
        }
    }
}

#[test]
fn reasoning_only_model_gets_its_level_and_none_when_off() {
    let on = send(
        "gpt-5.6-luna",
        json!({ "output_config": { "effort": "xhigh" } }),
    );
    assert_eq!(
        on.fields,
        Some(json!({ "reasoning": { "effort": "xhigh" } }))
    );
    let off = send(
        "gpt-5.6-luna",
        json!({ "thinking": { "type": "disabled" }, "output_config": { "effort": "high" } }),
    );
    assert_eq!(
        off.fields,
        Some(json!({ "reasoning": { "effort": "none" } }))
    );
    assert!(!off.said.contains("thinking_mode"));
}

#[test]
fn per_turn_effort_is_read_from_the_last_message() {
    let natives = native_efforts(&listing());
    let req = json!({
        "model": "claude-opus-5.5",
        "thinking": { "type": "adaptive" },
        "messages": [
            { "role": "user", "content": "q", "output_config": { "effort": "low" } },
            { "role": "user", "content": "q2", "output_config": { "effort": "max" } }
        ],
    });
    let prepared =
        build_kiro_request(&serde_json::to_vec(&req).unwrap(), None, "c", &natives).unwrap();
    let body: Value = serde_json::from_slice(&prepared.body).unwrap();
    assert_eq!(
        body["additionalModelRequestFields"]["output_config"]["effort"],
        "max"
    );
    // 尚未拉取过模型列表：退回提示词预算
    let cold =
        build_kiro_request(&serde_json::to_vec(&req).unwrap(), None, "c", &Map::new()).unwrap();
    assert!(cold.think_tags);
}

fn parse_all(chunks: &[&str]) -> (String, String) {
    let mut p = ThinkParser::default();
    let mut think = String::new();
    let mut text = String::new();
    let pieces = chunks.iter().flat_map(|c| p.feed(c)).collect::<Vec<_>>();
    for piece in pieces.into_iter().chain(p.end()) {
        match piece {
            Piece::Think(t) => think.push_str(&t),
            Piece::Text(t) => text.push_str(&t),
        }
    }
    (think, text)
}

#[test]
fn think_parser_splits_tags_across_any_boundary() {
    let whole = "\n<thinking>\nstep one</thinking>\n\nThe answer.";
    for split in 0..=whole.len() {
        let (a, b) = whole.split_at(split);
        assert_eq!(
            parse_all(&[a, b]),
            ("step one".to_string(), "The answer.".to_string()),
            "split at {split}"
        );
    }
    let bytes: Vec<String> = whole.chars().map(String::from).collect();
    let refs: Vec<&str> = bytes.iter().map(String::as_str).collect();
    assert_eq!(
        parse_all(&refs),
        ("step one".to_string(), "The answer.".to_string())
    );
    // 不以标签开头：原样为正文，正文中的标签不拆
    assert_eq!(
        parse_all(&["<thin", "k> x <thinking>y</thinking>"]),
        (
            String::new(),
            "<think> x <thinking>y</thinking>".to_string()
        )
    );
    // 截断在思考中：剩余内容仍归思考
    assert_eq!(
        parse_all(&["<thinking>half</thi"]),
        ("half</thi".to_string(), String::new())
    );
}

#[test]
fn aggregated_reply_with_prompt_budget_has_a_thinking_block() {
    let mut bytes = Vec::new();
    for content in ["<think", "ing>plan</thinking>\n", "done"] {
        bytes.extend_from_slice(&encode_event_frame(
            &[
                (":message-type", "event"),
                (":event-type", "assistantResponseEvent"),
            ],
            serde_json::to_vec(&json!({ "content": content }))
                .unwrap()
                .as_slice(),
        ));
    }
    let msg =
        aggregate_eventstream_to_anthropic_json(&bytes, "m", "claude-sonnet-4.5", true).unwrap();
    assert_eq!(
        msg["content"],
        json!([{ "type": "thinking", "thinking": "plan" }, { "type": "text", "text": "done" }])
    );
    let plain =
        aggregate_eventstream_to_anthropic_json(&bytes, "m", "claude-sonnet-4.5", false).unwrap();
    assert_eq!(
        plain["content"][0]["text"],
        "<thinking>plan</thinking>\ndone"
    );
}
