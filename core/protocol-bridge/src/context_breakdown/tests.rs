//! `context_breakdown` 8 分区解析、`telemetry_spec.phase_rules` 与 `inspect-inbound` 测试。

use serde_json::{Value, json};

use super::{extract_context_breakdown, raw_json_tokens, tokens_of};
use crate::ir::ProtocolKind;
use crate::telemetry_spec::telemetry_specs_json;
use crate::ws_emulate::handle_inspect_inbound;

fn str_list(val: &Value, key: &str) -> Vec<String> {
    val.get(key)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn all_when(val: &Value, conds: Option<&Value>) -> bool {
    let Some(arr) = conds.and_then(Value::as_array) else {
        return true;
    };
    arr.iter().all(|pair| {
        let Some(items) = pair.as_array() else {
            return false;
        };
        let Some(ptr) = items.first().and_then(Value::as_str) else {
            return false;
        };
        let Some(allowed) = items.get(1).and_then(Value::as_array) else {
            return false;
        };
        val.pointer(ptr)
            .and_then(Value::as_str)
            .is_some_and(|s| allowed.iter().any(|a| a.as_str() == Some(s)))
    })
}

fn visit_nested<F: FnMut(&Value)>(val: &Value, paths: &[String], f: &mut F) {
    if paths.is_empty() {
        f(val);
        return;
    }
    if let Some(arr) = val.pointer(&paths[0]).and_then(Value::as_array) {
        for item in arr {
            visit_nested(item, &paths[1..], f);
        }
    }
}

fn eval_rule(root: &Value, rule: &Value) -> bool {
    if !all_when(root, rule.get("when")) {
        return false;
    }
    let each_at = str_list(rule, "each_at");
    let any_non_empty_str = str_list(rule, "any_non_empty_str");
    let any_non_null = str_list(rule, "any_non_null");
    let any_non_empty_array = str_list(rule, "any_non_empty_array");
    let any_bool_true = str_list(rule, "any_bool_true");
    let any_bool_not_true = str_list(rule, "any_bool_not_true");
    let always = rule.get("always").and_then(Value::as_bool).unwrap_or(false);

    let mut matched = false;
    visit_nested(root, &each_at, &mut |item| {
        if matched || !all_when(item, rule.get("item_when")) {
            return;
        }
        let guard_ok = any_bool_not_true
            .iter()
            .all(|p| item.pointer(p).and_then(Value::as_bool) != Some(true));
        if !guard_ok {
            return;
        }
        let hit = always
            || any_non_empty_str.iter().any(|p| {
                item.pointer(p)
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty())
            })
            || any_non_null
                .iter()
                .any(|p| item.pointer(p).is_some_and(|v| !v.is_null()))
            || any_non_empty_array.iter().any(|p| {
                item.pointer(p)
                    .and_then(Value::as_array)
                    .is_some_and(|a| !a.is_empty())
            })
            || any_bool_true
                .iter()
                .any(|p| item.pointer(p).and_then(Value::as_bool) == Some(true));
        if hit {
            matched = true;
        }
    });
    matched
}

fn any_rule_matches(rules: &Value, chunk: &Value) -> bool {
    rules
        .as_array()
        .is_some_and(|arr| arr.iter().any(|r| eval_rule(chunk, r)))
}

fn detect_phase(spec: &Value, chunk: &Value) -> Option<&'static str> {
    if any_rule_matches(&spec["tool_calling_rules"], chunk) {
        Some("tool_calling")
    } else if any_rule_matches(&spec["thinking_rules"], chunk) {
        Some("thinking")
    } else if any_rule_matches(&spec["answering_rules"], chunk) {
        Some("answering")
    } else {
        None
    }
}

fn find_part<'a>(bd: &'a Value, kind: &str) -> Option<&'a Value> {
    bd["parts"]
        .as_array()?
        .iter()
        .find(|p| p["kind"].as_str() == Some(kind))
}

#[test]
fn token_estimators_handle_ascii_and_cjk() {
    assert_eq!(tokens_of("abcd"), 1);
    assert_eq!(tokens_of("abcde"), 2);
    assert_eq!(tokens_of("你好世界"), 4);
    assert!(raw_json_tokens(&json!({"name": "Read"})) >= 4);
}

#[test]
fn anthropic_extracts_all_parts_mcp_groups_files_results_memory_skills_and_previews() {
    let req = json!({
        "model": "claude-sonnet-4",
        "system": [
            { "type": "text", "text": "x-anthropic-billing-header: foo" },
            {
                "type": "text",
                "text": "You are Claude Code.\nContents of /repo/CLAUDE.md (project instructions):\nAlways write clean Rust.\nThe following skills are available for use with the Skill tool:\n- deploy: deploy safely\n\nFollow rules."
            }
        ],
        "tools": [
            { "name": "Read", "description": "Read a file", "input_schema": {} },
            { "name": "Bash", "description": "Run shell", "input_schema": {} },
            { "name": "mcp__github__list_prs", "description": "List PRs", "input_schema": {} },
            { "name": "mcp__github__get_issue", "description": "Get issue", "input_schema": {} }
        ],
        "messages": [
            {
                "role": "user",
                "content": [
                    { "type": "text", "text": "<system-reminder>Keep output concise.</system-reminder>" },
                    { "type": "text", "text": "Inspect Cargo.toml and run git status" }
                ]
            },
            {
                "role": "assistant",
                "content": [
                    { "type": "thinking", "thinking": "Let me read Cargo.toml and check git status." },
                    { "type": "tool_use", "id": "tu_1", "name": "Read", "input": { "file_path": "/repo/Cargo.toml" } },
                    { "type": "tool_use", "id": "tu_2", "name": "Bash", "input": { "command": "git status" } },
                    { "type": "tool_use", "id": "tu_3", "name": "Bash", "input": { "command": "cat /repo/README.md" } }
                ]
            },
            {
                "role": "user",
                "content": [
                    { "type": "tool_result", "tool_use_id": "tu_1", "content": "[package]\nname = \"demo\"" },
                    { "type": "tool_result", "tool_use_id": "tu_2", "content": "On branch main" },
                    { "type": "tool_result", "tool_use_id": "tu_3", "content": "# Demo README" }
                ]
            }
        ]
    });

    let out = extract_context_breakdown(ProtocolKind::Anthropic, &req, true);
    let bd = &out["context_breakdown"];
    assert_eq!(bd["turns"], 1);
    assert!(find_part(bd, "system").is_some());
    assert!(find_part(bd, "skills").is_some());
    let memory = find_part(bd, "memory").expect("memory");
    assert!(
        memory["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["name"] == "/repo/CLAUDE.md")
    );
    assert!(
        memory["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["name"] == "reminders")
    );

    let tools = find_part(bd, "tools").expect("tools");
    let gh = tools["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["name"] == "github")
        .expect("mcp github group");
    assert_eq!(gh["tag"], "mcp");
    assert_eq!(gh["n"], 2);

    let files = find_part(bd, "files").expect("files");
    assert!(
        files["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["name"] == "/repo/Cargo.toml" && i["tag"] == "read")
    );
    assert!(
        files["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["name"] == "/repo/README.md" && i["tag"] == "shell")
    );

    let results = find_part(bd, "results").expect("results");
    assert!(
        results["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["name"] == "Bash" && i["tag"] == "result")
    );

    assert!(!out["preview_sections"].as_array().unwrap().is_empty());
}

#[test]
fn openai_chat_responses_and_gemini_extract_cleanly() {
    let oai = json!({
        "model": "gpt-5",
        "tools": [{ "type": "function", "function": { "name": "read_file", "parameters": {} } }],
        "messages": [
            { "role": "system", "content": "Instructions from: /work/AGENTS.md\nBe helpful." },
            { "role": "user", "content": "Check src/lib.rs" },
            {
                "role": "assistant",
                "reasoning_content": "Thinking about src/lib.rs",
                "tool_calls": [{ "id": "call_1", "type": "function", "function": { "name": "read_file", "arguments": "{\"path\":\"src/lib.rs\"}" } }]
            },
            { "role": "tool", "tool_call_id": "call_1", "content": "pub fn main() {}" }
        ]
    });
    let oai_out = extract_context_breakdown(ProtocolKind::OpenAiChat, &oai, false);
    assert!(oai_out["preview_sections"].as_array().unwrap().is_empty());
    assert!(find_part(&oai_out["context_breakdown"], "memory").is_some());
    assert!(find_part(&oai_out["context_breakdown"], "files").is_some());

    let resp = json!({
        "model": "gpt-5.2-codex",
        "previous_response_id": "resp_prev_123",
        "instructions": "<skills_instructions>Use skills wisely</skills_instructions>",
        "tools": [{ "type": "function", "name": "shell", "parameters": {} }],
        "input": [
            { "role": "user", "content": [{ "type": "input_text", "text": "Hello" }, { "type": "input_image", "image_url": "data:image/png;base64,AAA" }] },
            { "type": "function_call", "call_id": "fc_1", "name": "shell", "arguments": "{\"cmd\":\"ls -la\"}" },
            { "type": "function_call_output", "call_id": "fc_1", "output": "Cargo.toml\nsrc/" }
        ]
    });
    let resp_out = extract_context_breakdown(ProtocolKind::OpenAiResponses, &resp, false);
    assert_eq!(resp_out["context_breakdown"]["held"], true);
    assert!(find_part(&resp_out["context_breakdown"], "skills").is_some());
    assert!(find_part(&resp_out["context_breakdown"], "files").is_some());
    assert!(find_part(&resp_out["context_breakdown"], "results").is_some());

    let gem = json!({
        "systemInstruction": { "parts": [{ "text": "# Project Context\n## /app/AGENTS.md\nRules here\n<available_skills>\n<skill>x</skill>\n</available_skills>" }] },
        "tools": [{ "functionDeclarations": [{ "name": "mcp__docs__search", "description": "Search docs" }] }],
        "contents": [
            { "role": "user", "parts": [{ "text": "Find docs" }] },
            { "role": "model", "parts": [{ "thought": true, "text": "Need to search" }, { "functionCall": { "name": "mcp__docs__search", "args": { "q": "cpui" } } }] },
            { "role": "user", "parts": [{ "functionResponse": { "name": "mcp__docs__search", "response": { "hits": 3 } } }] }
        ]
    });
    let gem_out = extract_context_breakdown(ProtocolKind::Gemini, &gem, false);
    assert!(find_part(&gem_out["context_breakdown"], "memory").is_some());
    assert!(find_part(&gem_out["context_breakdown"], "skills").is_some());
    assert!(find_part(&gem_out["context_breakdown"], "tools").is_some());
    assert!(find_part(&gem_out["context_breakdown"], "results").is_some());
}

#[test]
fn telemetry_spec_phase_rules_parse_and_classify_all_four_protocols() {
    let specs = telemetry_specs_json();
    assert!(specs.is_object(), "TELEMETRY_SPECS_JSON must be valid JSON");

    let oai = &specs["openai_chat"]["phase_rules"];
    assert_eq!(
        detect_phase(
            oai,
            &json!({"choices":[{"delta":{"reasoning_content":"hmm"}}]})
        ),
        Some("thinking")
    );
    assert_eq!(
        detect_phase(
            oai,
            &json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"name":"Read"}}]}}]})
        ),
        Some("tool_calling")
    );
    assert_eq!(
        detect_phase(oai, &json!({"choices":[{"delta":{"content":"Hello"}}]})),
        Some("answering")
    );

    let resp = &specs["openai_responses"]["phase_rules"];
    assert_eq!(
        detect_phase(
            resp,
            &json!({"type":"response.reasoning_summary_text.delta","delta":"step 1"})
        ),
        Some("thinking")
    );
    assert_eq!(
        detect_phase(
            resp,
            &json!({"type":"response.output_item.added","item":{"type":"function_call","name":"Read"}})
        ),
        Some("tool_calling")
    );
    assert_eq!(
        detect_phase(
            resp,
            &json!({"type":"response.output_text.delta","delta":"done"})
        ),
        Some("answering")
    );

    let anth = &specs["anthropic"]["phase_rules"];
    assert_eq!(
        detect_phase(
            anth,
            &json!({"type":"content_block_start","content_block":{"type":"thinking"}})
        ),
        Some("thinking")
    );
    assert_eq!(
        detect_phase(
            anth,
            &json!({"type":"content_block_delta","delta":{"thinking":"..."}})
        ),
        Some("thinking")
    );
    assert_eq!(
        detect_phase(
            anth,
            &json!({"type":"content_block_start","content_block":{"type":"tool_use","name":"Read"}})
        ),
        Some("tool_calling")
    );
    assert_eq!(
        detect_phase(
            anth,
            &json!({"type":"content_block_delta","delta":{"text":"Hi"}})
        ),
        Some("answering")
    );

    let gem = &specs["gemini"]["phase_rules"];
    assert_eq!(
        detect_phase(
            gem,
            &json!({"candidates":[{"content":{"parts":[{"thought":true,"text":"pondering"}]}}]})
        ),
        Some("thinking")
    );
    assert_eq!(
        detect_phase(
            gem,
            &json!({"candidates":[{"content":{"parts":[{"functionCall":{"name":"Read"}}]}}]})
        ),
        Some("tool_calling")
    );
    assert_eq!(
        detect_phase(
            gem,
            &json!({"candidates":[{"content":{"parts":[{"text":"Final answer"}]}}]})
        ),
        Some("answering")
    );
    assert!(!any_rule_matches(
        &gem["answering_rules"],
        &json!({"candidates":[{"content":{"parts":[{"thought":true,"text":"secret thought"}]}}]})
    ));
}

#[test]
fn inspect_inbound_honors_include_context_and_include_preview_flags() {
    let raw = serde_json::to_vec(&json!({
        "model": "claude-sonnet-4",
        "system": "You are a helpful coding assistant.",
        "messages": [{ "role": "user", "content": "Hello" }]
    }))
    .unwrap();

    let off = handle_inspect_inbound(&json!({ "protocol": "anthropic" }), &raw).unwrap();
    assert!(off.get("context_breakdown").is_none());
    assert!(off.get("preview_sections").is_none());

    let ctx_only = handle_inspect_inbound(
        &json!({ "protocol": "anthropic", "include_context": true }),
        &raw,
    )
    .unwrap();
    assert!(ctx_only["context_breakdown"]["parts"].is_array());
    assert!(ctx_only.get("preview_sections").is_none());

    let with_preview = handle_inspect_inbound(
        &json!({ "protocol": "anthropic", "include_context": true, "include_preview": true }),
        &raw,
    )
    .unwrap();
    assert!(with_preview["context_breakdown"]["parts"].is_array());
    assert!(
        !with_preview["preview_sections"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn preview_sections_scrub_common_secrets_without_redact_middleware() {
    let req = json!({
        "model": "claude-sonnet-4",
        "system": "Use Authorization: Bearer tok_super_secret_12345 and x-api-key: hdr_secret_value_99",
        "messages": [
            {
                "role": "user",
                "content": "My keys are sk-ant-1234567890abcdef, ksk_1234567890abcdef, ghp_1234567890abcdef, AIzaSyD1234567890abcd and ?api_key=qs_secret_777888"
            }
        ]
    });
    let out = extract_context_breakdown(ProtocolKind::Anthropic, &req, true);
    let dump = out["preview_sections"].to_string();
    for leaked in [
        "tok_super_secret_12345",
        "hdr_secret_value_99",
        "1234567890abcdef",
        "SyD1234567890abcd",
        "qs_secret_777888",
    ] {
        assert!(
            !dump.contains(leaked),
            "secret leaked into protocol-bridge preview_sections: {leaked} -> {dump}"
        );
    }
    assert!(dump.contains("[REDACTED]"));
}
