//! ChatGPT Codex 协议兼容性与真实响应样本的单元测试。

use serde_json::{Value, json};
use zenpie_plugins_kit::{header, header_value};

use crate::*;

#[test]
fn tool_names_and_strict_schema_match_codex_backend_rules() {
    // 1. 工具名清洗：合法名原样保留，非法名（空格、冒号、中文、超长）按 55 字节 + 8 位 sha256 规整
    assert_eq!(codex_tool_name("read_file.v1-beta"), "read_file.v1-beta");
    let bad = "mcp:server/search tools 中文";
    let clean = codex_tool_name(bad);
    assert!(is_valid_codex_tool_name(&clean));
    assert!(clean.starts_with("mcp_server_search_tools_"));
    assert_eq!(clean, codex_tool_name(bad), "同一非法名称哈希必须稳定");

    let overlong = format!("bad:{}", "x".repeat(80));
    let clean_long = codex_tool_name(&overlong);
    assert!(is_valid_codex_tool_name(&clean_long));
    assert_eq!(clean_long.len(), 55 + 1 + 8);

    // 2. 端到端 normalize_responses_body 覆盖 tools / namespace / input / tool_choice 与 strict 规则
    let raw = serde_json::to_vec(&json!({
        "model": "gpt-5.4",
        "tools": [
            {
                "type": "function",
                "name": "mcp:calc tool",
                "parameters": {
                    "type": "object",
                    "properties": { "x": { "oneOf": [{"type": "string"}, {"type": "number"}] } }
                }
            },
            {
                "type": "function",
                "name": "strict_oneof_convertible",
                "strict": true,
                "parameters": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["bound", "oneOf"],
                    "properties": {
                        "bound": { "oneOf": [{"type": "string"}, {"type": "number"}] },
                        "oneOf": { "type": "string" }
                    }
                }
            },
            {
                "type": "function",
                "name": "strict_lookaround_downgrade",
                "strict": true,
                "parameters": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["slug"],
                    "properties": {
                        "slug": { "type": "string", "pattern": "^(?!admin)[a-z]+$" }
                    }
                }
            },
            {
                "type": "function",
                "name": "strict_valid_kept",
                "strict": true,
                "parameters": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["path"],
                    "properties": {
                        "path": { "type": "string" }
                    }
                }
            },
            {
                "type": "namespace",
                "name": "ns",
                "tools": [
                    {
                        "type": "function",
                        "name": "bad name",
                        "strict": true,
                        "parameters": {
                            "type": "object",
                            "properties": { "opt": { "type": "string" } }
                        }
                    }
                ]
            }
        ],
        "tool_choice": { "type": "function", "name": "mcp:calc tool" },
        "input": [
            { "type": "message", "role": "user", "content": [{"type": "input_text", "text": "run"}] },
            { "type": "function_call", "call_id": "c1", "name": "mcp:calc tool", "arguments": "{}" },
            { "type": "function_call_output", "call_id": "c1", "output": "42" }
        ]
    }))
    .expect("json");

    let prep = normalize_responses_body(&raw).expect("normalize");
    let out: Value = serde_json::from_slice(&prep.body).expect("out");
    let tools = out["tools"].as_array().expect("tools");
    let expected_calc = codex_tool_name("mcp:calc tool");
    assert_eq!(tools[0]["name"], expected_calc);
    assert_eq!(tools[0]["strict"], false, "未传 strict 应默认补 false");

    // strict_oneof_convertible: schema 关键字 oneOf 转为 anyOf，同名属性 properties.oneOf 保持不变
    assert_eq!(tools[1]["strict"], true);
    assert!(
        tools[1]["parameters"]["properties"]["bound"]
            .get("oneOf")
            .is_none()
    );
    assert!(tools[1]["parameters"]["properties"]["bound"]["anyOf"].is_array());
    assert_eq!(
        tools[1]["parameters"]["properties"]["oneOf"]["type"],
        "string"
    );

    // lookaround 正则降级为 strict: false
    assert_eq!(tools[2]["strict"], false);
    // 合法 strict schema 保持 strict: true
    assert_eq!(tools[3]["strict"], true);
    // namespace 内部工具名与 strict 同样生效
    let nested = &tools[4]["tools"][0];
    assert_eq!(nested["name"], codex_tool_name("bad name"));
    assert_eq!(nested["strict"], false);

    // tool_choice 与 input 中的 function_call 名称一致替换
    assert_eq!(out["tool_choice"]["name"], expected_calc);
    assert_eq!(out["input"][1]["name"], expected_calc);

    // 3. 补充 strict schema 边界用例（items/$defs 嵌套 oneOf、const-only、enum-only、root anyOf、无 parameters、幂等性）
    let mut strict_cases = json!({
        "tools": [
            {
                "type": "function",
                "name": "nested_defs_oneof",
                "strict": true,
                "parameters": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["a"],
                    "properties": {
                        "a": { "type": "array", "items": { "oneOf": [{"$ref": "#/$defs/x"}, {"type": "null"}] } }
                    },
                    "$defs": {
                        "x": { "oneOf": [{"type": "integer", "const": 1}, {"type": "integer", "const": 2}] }
                    }
                }
            },
            {
                "type": "function",
                "name": "const_alone_fails",
                "strict": true,
                "parameters": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["q"],
                    "properties": { "q": { "oneOf": [{"const": "a"}, {"const": "b"}] } }
                }
            },
            {
                "type": "function",
                "name": "enum_alone_passes",
                "strict": true,
                "parameters": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["q"],
                    "properties": { "q": { "oneOf": [{"enum": ["a"]}, {"type": "number"}] } }
                }
            },
            {
                "type": "function",
                "name": "root_anyof_fails",
                "strict": true,
                "parameters": {
                    "anyOf": [{ "type": "object", "additionalProperties": false, "required": ["q"], "properties": {"q": {"type": "string"}} }]
                }
            },
            {
                "type": "function",
                "name": "no_params_fails",
                "strict": true
            }
        ]
    });
    let sc_obj = strict_cases.as_object_mut().expect("obj");
    assert!(normalize_tool_strict(sc_obj));
    assert_eq!(sc_obj["tools"][0]["strict"], true);
    assert!(sc_obj["tools"][0]["parameters"]["properties"]["a"]["items"]["anyOf"].is_array());
    assert!(sc_obj["tools"][0]["parameters"]["$defs"]["x"]["anyOf"].is_array());
    assert_eq!(sc_obj["tools"][1]["strict"], false);
    assert_eq!(sc_obj["tools"][2]["strict"], true);
    assert!(sc_obj["tools"][2]["parameters"]["properties"]["q"]["anyOf"].is_array());
    assert_eq!(sc_obj["tools"][3]["strict"], false);
    assert_eq!(sc_obj["tools"][4]["strict"], false);
    assert!(!normalize_tool_strict(sc_obj), "二次执行必须幂等");

    // 4. 工具名反向还原（JSON 终态 + SSE 流式事件）
    let calc_clean = codex_tool_name("mcp:calc tool");
    let renamed = vec![(calc_clean.clone(), "mcp:calc tool".to_string())];
    let mut completed = json!({
        "id": "resp_1",
        "output": [
            {"type": "function_call", "call_id": "c1", "name": calc_clean, "arguments": "{}"}
        ]
    });
    assert!(restore_tool_names_in_value(&mut completed, &renamed));
    assert_eq!(completed["output"][0]["name"], "mcp:calc tool");

    let sse_in = format!(
        "event: response.output_item.done\ndata: {{\"type\":\"response.output_item.done\",\"item\":{{\"type\":\"function_call\",\"call_id\":\"c1\",\"name\":\"{calc_clean}\",\"arguments\":\"{{}}\"}}}}\n\n"
    );
    let mut restorer = SseToolNameRestorer::new(&renamed);
    let mut sse_bytes = restorer.push(sse_in.as_bytes());
    sse_bytes.extend_from_slice(&restorer.finish());
    let sse_out = String::from_utf8(sse_bytes).expect("utf8 sse");
    assert!(sse_out.contains("\"name\":\"mcp:calc tool\""));
    assert!(!sse_out.contains(&calc_clean));
}

#[test]
fn prompt_cache_key_compact_cleaning_audio_and_catalog_metadata() {
    // 1. GPT-6.2+ 不同 caller instructions 即使首句 user 相同，也必须算出不同 prompt_cache_key
    let mk_62 = |instr: &str, extra_turn: bool| {
        let mut items = vec![
            json!({"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hello"}]}),
        ];
        if extra_turn {
            items.push(json!({"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "hi"}]}));
            items.push(json!({"type": "message", "role": "user", "content": [{"type": "input_text", "text": "next"}]}));
        }
        let raw = serde_json::to_vec(&json!({
            "model": "gpt-6.2-astra",
            "instructions": instr,
            "input": items
        }))
        .expect("json");
        normalize_responses_body_with_instructions(&raw, Some("Official Astra")).expect("norm")
    };
    let t1_a = mk_62("System A", false);
    let t2_a = mk_62("System A", true);
    let t1_b = mk_62("System B", false);
    assert_eq!(
        t1_a.prompt_cache_key, t2_a.prompt_cache_key,
        "同一会话多轮应保持相同 prompt_cache_key"
    );
    assert_ne!(
        t1_a.prompt_cache_key, t1_b.prompt_cache_key,
        "GPT-6.2+ 下不同系统提示词不得撞出相同 prompt_cache_key"
    );

    // 无 user 消息时不生成 prompt_cache_key，且 auth_headers 保留客户端原有 session-id / thread-id
    let no_user = normalize_responses_body(br#"{"model":"gpt-5.4","input":[]}"#).expect("no user");
    assert!(no_user.prompt_cache_key.is_none());
    let preserved_hdrs = auth_headers_with_context(
        &json!([
            header("session-id", "client-sess-1"),
            header("thread-id", "client-sess-1"),
            header("session_id", "legacy_drop"),
            header("conversation_id", "legacy_drop")
        ]),
        &CodexHeaderCtx {
            access_token: "at_1",
            account_id: None,
            client_version: "0.179.0",
            expect_sse: true,
            prompt_cache_key: None,
            model: Some("gpt-5.4"),
            service_tier: None,
            turn_state: None,
            cookie_header: None,
        },
    );
    let ph_val = Value::Array(preserved_hdrs);
    assert_eq!(
        header_value(&ph_val, "session-id").as_deref(),
        Some("client-sess-1")
    );
    assert_eq!(
        header_value(&ph_val, "thread-id").as_deref(),
        Some("client-sess-1")
    );
    assert!(header_value(&ph_val, "session_id").is_none());
    assert!(header_value(&ph_val, "conversation_id").is_none());

    // 2. input_audio 规整为 Codex audio_url 形态
    let raw_audio = serde_json::to_vec(&json!({
        "model": "gpt-6.3-astra",
        "input": [{
            "type": "message",
            "role": "user",
            "content": [
                {"type": "input_text", "text": "transcribe"},
                {"type": "input_audio", "input_audio": {"data": "SUQzAw==", "format": "mp3"}},
                {"type": "input_audio", "audio_url": "data:audio/wav;base64,UklGRg=="}
            ]
        }]
    }))
    .expect("json");
    let out_audio: Value =
        serde_json::from_slice(&normalize_responses_body(&raw_audio).expect("norm").body)
            .expect("json");
    assert_eq!(out_audio["input"][0]["role"], "developer");
    let parts = out_audio["input"][1]["content"].as_array().expect("parts");
    assert_eq!(parts[1]["audio_url"], "data:audio/mpeg;base64,SUQzAw==");
    assert!(parts[1].get("input_audio").is_none());
    assert_eq!(parts[2]["audio_url"], "data:audio/wav;base64,UklGRg==");

    // 3. /responses/compact 清洗：剥离跨厂商明文 reasoning、哈希超长 call_id、清洗非法工具名
    let long_cid = format!("call_{}", "z".repeat(70));
    let raw_compact = serde_json::to_vec(&json!({
        "model": "gpt-5.4",
        "input": [
            {"type": "reasoning", "content": [{"type": "reasoning_text", "text": "claude thought"}]},
            {"type": "reasoning", "encrypted_content": "gAAAA_valid", "summary": []},
            {"type": "function_call", "id": "fc_1", "call_id": long_cid, "name": "mcp:bad tool", "arguments": "{}"},
            {"type": "function_call_output", "id": "fco_1", "call_id": long_cid, "output": "ok"}
        ]
    }))
    .expect("json");
    let prep_compact = normalize_compact_body(&raw_compact).expect("compact");
    let out_compact: Value = serde_json::from_slice(&prep_compact.body).expect("json");
    let c_items = out_compact["input"].as_array().expect("items");
    assert_eq!(
        c_items.len(),
        3,
        "无 encrypted_content 的跨厂商 reasoning 应被剥离"
    );
    assert_eq!(c_items[0]["encrypted_content"], "gAAAA_valid");
    assert_eq!(c_items[1]["call_id"].as_str().unwrap().len(), 64);
    assert_eq!(c_items[1]["call_id"], c_items[2]["call_id"]);
    assert_eq!(c_items[1]["name"], codex_tool_name("mcp:bad tool"));

    // 4. catalog 新增 max_context_window / service_tiers / audio 模态，以及 PKCE Scope 与 usage_headers
    let cat = catalog_models(
        &json!({
            "models": [{
                "slug": "gpt-6.3-astra",
                "display_name": "GPT-6.3 Astra",
                "context_window": 272000,
                "max_context_window": 1000000,
                "input_modalities": ["text", "image", "audio"],
                "service_tiers": [{"id": "priority"}, {"id": "ultrafast"}]
            }]
        }),
        None,
    );
    assert_eq!(cat[0]["limit"]["context"], 272_000);
    assert_eq!(cat[0]["limit"]["max_context"], 1_000_000);
    assert_eq!(cat[0]["capabilities"]["input"]["audio"], true);
    assert_eq!(cat[0]["service_tiers"], json!(["priority", "ultrafast"]));

    let auth_url = build_host_pkce_authorization_url(DEFAULT_AUTH_BASE, DEFAULT_CLIENT_ID);
    assert!(auth_url.contains("api.connectors.read"));
    assert!(auth_url.contains("api.connectors.invoke"));

    let uh = Value::Array(usage_headers("at_1", Some("acct-1"), "0.179.0"));
    assert!(
        header_value(&uh, "version").is_none(),
        "/wham/usage 不带 version 头"
    );
    assert_eq!(
        header_value(&uh, "originator").as_deref(),
        Some("codex_cli_rs")
    );
}

#[test]
fn cached_web_search_replay_and_responses_lite_behavior() {
    // 1. 历史含 web_search_call 且未提供工具 -> 注入 cached web_search 并把 tool_choice 设为 none
    let raw = serde_json::to_vec(&json!({
        "model": "gpt-5.4",
        "input": [
            {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "q"}]},
            {"type": "web_search_call", "id": "ws_1", "action": {"type": "search", "query": "rust"}}
        ]
    }))
    .expect("json");
    let prep = normalize_responses_body(&raw).expect("normalize");
    let out: Value = serde_json::from_slice(&prep.body).expect("out");
    assert_eq!(
        out["tools"],
        json!([{"type": "web_search", "external_web_access": false}])
    );
    assert_eq!(out["tool_choice"], "none");

    // 2. 已声明 web.run（namespace web -> run）时不得再注入托管 web_search（否则后端 400）
    let raw_web_run = serde_json::to_vec(&json!({
        "model": "gpt-5.4",
        "tools": [{
            "type": "namespace",
            "name": "web",
            "tools": [{"type": "function", "name": "run", "strict": false}]
        }],
        "input": [
            {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "q"}]},
            {"type": "web_search_call", "action": {"type": "search", "query": "rust"}}
        ]
    }))
    .expect("json");
    let prep_wr = normalize_responses_body(&raw_web_run).expect("normalize");
    let out_wr: Value = serde_json::from_slice(&prep_wr.body).expect("out");
    assert_eq!(out_wr["tools"].as_array().expect("tools").len(), 1);

    // 3. Responses Lite（含 additional_tools）不注入顶层 instructions，且把 cached search 写入 additional_tools
    let raw_lite = serde_json::to_vec(&json!({
        "model": "gpt-5.4",
        "reasoning": {"effort": "high", "context": "all_turns"},
        "input": [
            {"type": "additional_tools", "role": "developer", "tools": []},
            {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "q"}]},
            {"type": "web_search_call", "action": {"type": "search", "query": "rust"}}
        ]
    }))
    .expect("json");
    let prep_lite =
        normalize_responses_body_with_instructions(&raw_lite, Some("Official Base Prompt"))
            .expect("normalize lite");
    let out_lite: Value = serde_json::from_slice(&prep_lite.body).expect("out lite");
    assert!(
        out_lite.get("instructions").is_none(),
        "Responses Lite 空 instructions 不应重复拼接官方 base_instructions"
    );
    assert!(out_lite.get("tools").is_none());
    assert_eq!(
        out_lite["input"][0]["tools"],
        json!([{"type": "web_search", "external_web_access": false}])
    );
    assert!(
        out_lite["reasoning"].get("summary").is_none(),
        "Lite 模式不强行补 reasoning.summary"
    );
}

#[test]
fn reasoning_effort_defaults_gpt62_instructions_and_standalone_notifications() {
    // 1. GPT-6.2+ instructions_after_input 判断与下沉
    assert!(!instructions_after_input("gpt-5.4"));
    assert!(!instructions_after_input("gpt-6.1-sol"));
    assert!(instructions_after_input("gpt-6.2-sol"));
    assert!(instructions_after_input("codex/gpt-6.2-astra"));
    assert!(instructions_after_input("gpt-7"));

    let raw_62 = serde_json::to_vec(&json!({
        "model": "gpt-6.2-astra",
        "reasoning": {"effort": "ultra"},
        "input": [
            {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hi"}]}
        ]
    }))
    .expect("json");
    let prep_62 =
        normalize_responses_body_with_instructions(&raw_62, Some("Official GPT-6.2 Prompt"))
            .expect("normalize 6.2");
    let out_62: Value = serde_json::from_slice(&prep_62.body).expect("out 6.2");
    assert!(
        out_62.get("instructions").is_none(),
        "GPT-6.2+ 顶层 instructions 应下沉至 input[0]"
    );
    assert_eq!(out_62["input"][0]["role"], "developer");
    assert_eq!(
        out_62["input"][0]["content"][0]["text"],
        "Official GPT-6.2 Prompt"
    );
    assert_eq!(out_62["reasoning"]["effort"], "max");
    assert_eq!(out_62["reasoning"]["summary"], "auto");
    assert_eq!(out_62["include"], json!(["reasoning.encrypted_content"]));
    assert_eq!(out_62["parallel_tool_calls"], true);
    assert_eq!(out_62["text"]["verbosity"], "medium");

    // 2. persistent -> disabled；effort == none 时移除 include
    let raw_none = serde_json::to_vec(&json!({
        "model": "gpt-5.4",
        "reasoning": {"effort": "none"},
        "include": ["reasoning.encrypted_content"],
        "input": "hello"
    }))
    .expect("json");
    let out_none: Value =
        serde_json::from_slice(&normalize_responses_body(&raw_none).expect("norm").body)
            .expect("json");
    assert!(out_none.get("include").is_none());

    let raw_pers = serde_json::to_vec(&json!({
        "model": "gpt-5.4",
        "reasoning": {"effort": "persistent"},
        "input": "hello"
    }))
    .expect("json");
    let out_pers: Value =
        serde_json::from_slice(&normalize_responses_body(&raw_pers).expect("norm").body)
            .expect("json");
    assert_eq!(out_pers["reasoning"]["effort"], "disabled");

    // 3. first_line 匹配时保留调用方 Codex 原生指令，不重复包 developer 消息
    let raw_same_first = serde_json::to_vec(&json!({
        "model": "gpt-5.4",
        "instructions": "You are Codex.\nExtra caller detail",
        "input": "hello"
    }))
    .expect("json");
    let out_same: Value = serde_json::from_slice(
        &normalize_responses_body_with_instructions(
            &raw_same_first,
            Some("You are Codex.\nCached variant"),
        )
        .expect("norm")
        .body,
    )
    .expect("json");
    assert_eq!(
        out_same["instructions"],
        "You are Codex.\nExtra caller detail"
    );
    assert_eq!(out_same["input"].as_array().expect("arr").len(), 1);

    // 4. 独立无 call_id 通知放行、local_shell_call 配对 function_call_output、超 16 KiB 孤儿 UTF-8 截断
    let big_orphan = "中".repeat(6_000); // 18_000 bytes
    let raw_items = serde_json::to_vec(&json!({
        "model": "gpt-5.4",
        "input": [
            {"type": "function_call_output", "id": "notif_1", "name": "agent_note", "output": "background done"},
            {"type": "local_shell_call", "call_id": "sh_1", "action": {"type": "exec"}},
            {"type": "function_call_output", "call_id": "sh_1", "output": "shell ok"},
            {"type": "function_call_output", "call_id": "missing_99", "output": big_orphan}
        ]
    }))
    .expect("json");
    let out_items: Value =
        serde_json::from_slice(&normalize_responses_body(&raw_items).expect("norm").body)
            .expect("json");
    let arr = out_items["input"].as_array().expect("arr");
    assert_eq!(arr[0]["type"], "function_call_output");
    assert_eq!(arr[0]["id"], "notif_1", "独立通知应保留 id 并原样放行");
    assert_eq!(arr[2]["type"], "function_call_output");
    assert_eq!(arr[2]["call_id"], "sh_1");
    assert_eq!(arr[3]["role"], "assistant");
    let orphan_text = arr[3]["content"][0]["text"].as_str().expect("text");
    assert!(orphan_text.ends_with("\n...[truncated]"));
    assert!(orphan_text.len() < 16_200);
}

#[test]
fn catalog_priority_sorting_and_longest_prefix_instructions() {
    let raw = json!({
        "models": [
            {
                "slug": "gpt-5.2",
                "display_name": "GPT-5.2",
                "priority": 20,
                "base_instructions": "fallback base",
                "model_messages": { "instructions_template": "template wins" }
            },
            {
                "slug": "gpt-5.4",
                "display_name": "GPT-5.4",
                "priority": 1,
                "base_instructions": "base only"
            },
            {
                "slug": "gpt-5.4-codex",
                "display_name": "GPT-5.4 Codex",
                "priority": 5,
                "model_messages": { "instructions_template": "codex template" }
            }
        ]
    });
    let list = catalog_models(&raw, None);
    let ids: Vec<&str> = list.iter().filter_map(|m| m["id"].as_str()).collect();
    assert_eq!(ids, vec!["gpt-5.4", "gpt-5.4-codex", "gpt-5.2"]);

    let map = extract_base_instructions_map(&raw);
    assert_eq!(
        map.get("gpt-5.2").map(String::as_str),
        Some("template wins")
    );
    assert_eq!(map.get("gpt-5.4").map(String::as_str), Some("base only"));

    let map_val = json!(map);
    let obj = map_val.as_object().expect("obj");
    assert_eq!(
        lookup_base_instructions(obj, "codex/gpt-5.4-codex-2026-10-01").as_deref(),
        Some("codex template"),
        "最长前缀应命中 gpt-5.4-codex 而非 gpt-5.4"
    );
    assert_eq!(
        lookup_base_instructions(obj, "gpt-5.4-2026-11-01").as_deref(),
        Some("base only")
    );
}

#[test]
fn quota_handles_credits_spend_limit_workspace_overage_and_cloudflare() {
    // 1. 真实样本：Pro 周限 100% + allowed=false，但有可用 Credits（28263.24）-> healthy=true，单位 credits
    let pro_credits = json!({
        "plan_type": "pro",
        "rate_limit": {
            "allowed": false,
            "limit_reached": true,
            "primary_window": {
                "used_percent": 100,
                "limit_window_seconds": 604800,
                "reset_after_seconds": 384767,
                "reset_at": 1791640059
            },
            "secondary_window": null
        },
        "credits": {
            "has_credits": true,
            "unlimited": false,
            "overage_limit_reached": false,
            "balance": "28263.2358130000"
        },
        "spend_control": {"reached": false, "individual_limit": null}
    });
    let q_pro = parse_usage_response(&pro_credits).expect("pro credits");
    assert_eq!(q_pro["healthy"], true);
    assert!(q_pro.get("warning").is_none());
    assert_eq!(q_pro["unit"], "credits");
    assert!(q_pro.get("currency").is_none());
    assert_eq!(q_pro["display"], "28263.24 credits");
    assert_eq!(q_pro["on_credits"], true);
    assert_eq!(q_pro["windows"][0]["credits"], true);

    // Pro Credits 已耗尽（balance="0"）-> healthy=false
    let mut pro_spent = pro_credits.clone();
    pro_spent["credits"]["balance"] = json!("0");
    let q_spent = parse_usage_response(&pro_spent).expect("pro spent");
    assert_eq!(q_spent["healthy"], false);
    assert!(q_spent["warning"].is_string());

    // 2. 真实样本：ent26 企业席位（rate_limit=null，使用 spend_control.individual_limit USD）
    let ent26 = json!({
        "plan_type": "ent26",
        "rate_limit": null,
        "credits": {"has_credits": true, "unlimited": false, "overage_limit_reached": false, "balance": null},
        "spend_control": {
            "reached": false,
            "individual_limit": {
                "unit": "usd",
                "limit": "100",
                "used": "12.34",
                "remaining": "87.66",
                "used_percent": 12,
                "reset_after_seconds": 86400,
                "reset_at": 1798761600
            }
        }
    });
    let q_ent = parse_usage_response(&ent26).expect("ent26");
    assert_eq!(q_ent["tier"], "ChatGPT Enterprise");
    assert_eq!(q_ent["healthy"], true);
    assert_eq!(q_ent["unit"], "USD");
    assert_eq!(q_ent["used"], 12.34);
    assert_eq!(q_ent["limit"], 100.0);
    let win = &q_ent["windows"][0];
    assert_eq!(win["name"], "消费限额");
    assert_eq!(win["unit"], "USD");
    assert!((win["usage_percent"].as_f64().unwrap() - 12.34).abs() < 1e-9);

    // 3. 真实样本：self_serve_business_usage_based（credit 单位 + reset_after_seconds 回退）
    let biz_ub = json!({
        "plan_type": "self_serve_business_usage_based",
        "rate_limit": null,
        "spend_control": {
            "reached": false,
            "individual_limit": {
                "unit": "credit",
                "limit": "5100",
                "used": "186.58448004722595",
                "reset_after_seconds": 3600
            }
        }
    });
    let q_biz = parse_usage_response_with_now(&biz_ub, 1_700_000_000).expect("biz");
    assert_eq!(q_biz["tier"], "ChatGPT Business");
    assert_eq!(q_biz["unit"], "credits");
    assert_eq!(q_biz["windows"][0]["unit"], "credits");
    assert!(q_biz["windows"][0]["resets_at"].is_string());

    // 4. 工作区 overage 门控矩阵
    let business_overage = json!({
        "plan_type": "business",
        "rate_limit": {"allowed": false, "limit_reached": true},
        "credits": {"has_credits": false, "unlimited": false, "overage_limit_reached": false},
        "spend_control": {"reached": false},
        "rate_limit_reached_type": {"type": "rate_limit_reached"}
    });
    assert!(!is_codex_held(&business_overage));

    let mut team_overage = business_overage.clone();
    team_overage["plan_type"] = json!("team");
    assert!(
        is_codex_held(&team_overage),
        "team 属于 reserve 计划，无 credits 时拦截"
    );

    let mut biz_cap = business_overage.clone();
    biz_cap["spend_control"]["reached"] = json!(true);
    assert!(is_codex_held(&biz_cap));

    // 5. 非法/未知 spend_control.individual_limit 不应伪造 0% 或 100% 窗口
    for bad_limit in [
        json!(null),
        json!({"unit": "usd"}),
        json!({"unit": "usd", "limit": "100"}),
        json!({"unit": "usd", "limit": "100", "used": "-1"}),
        json!({"unit": "usd", "limit": "100", "used_percent": 12}),
        json!({"unit": "usd", "limit": "0", "used": "0"}),
    ] {
        let q_bad = parse_usage_response(&json!({
            "plan_type": "ent26",
            "rate_limit": null,
            "spend_control": { "reached": false, "individual_limit": bad_limit }
        }))
        .expect("bad spend limit parses safely");
        assert!(
            q_bad["windows"].as_array().expect("arr").is_empty(),
            "非法 spend_limit 不得产出窗口: {q_bad}"
        );
    }

    // 6. Cloudflare 挑战页与 detail 错误格式化
    let cf = format_usage_http_error(403, b"<html><title>Just a moment...</title></html>");
    assert!(cf.contains("Cloudflare"));
    assert!(cf.contains("HTTP 403"));
    let detail_err = format_usage_http_error(429, br#"{"detail":{"message":"too many requests"}}"#);
    assert!(detail_err.contains("too many requests"));
    assert_eq!(normalize_spend_unit("credit"), "credits");
    assert_eq!(normalize_spend_unit("eur"), "EUR");
}

#[test]
fn headers_keep_codex_client_guardian_and_sticky_turn_state_cookies() {
    // 1. 成对 Codex Desktop 头保留 originator 并升级版本号；guardian=reviewer 跳过 routing hint
    let hdrs = auth_headers_with_context(
        &json!([
            header("originator", "Codex Desktop"),
            header(
                "user-agent",
                "Codex Desktop/0.160.0-alpha.1 (Mac OS 26.6.0; arm64) unknown"
            ),
            header("x-codex-guardian", "reviewer"),
            header("cookie", "client_leak=1"),
            header("x-codex-turn-state", "foreign_state")
        ]),
        &CodexHeaderCtx {
            access_token: "at_1",
            account_id: Some("acct-1"),
            client_version: "0.179.0",
            expect_sse: true,
            prompt_cache_key: Some("pk_1"),
            model: Some("gpt-5.4"),
            service_tier: Some("priority"),
            turn_state: Some("acct_state_1"),
            cookie_header: Some("__cf_bm=abc; __oailb=node1"),
        },
    );
    let hval = Value::Array(hdrs);
    assert_eq!(
        header_value(&hval, "originator").as_deref(),
        Some("Codex Desktop")
    );
    assert_eq!(
        header_value(&hval, "user-agent").as_deref(),
        Some("Codex Desktop/0.179.0 (Mac OS 26.6.0; arm64) unknown")
    );
    assert!(header_value(&hval, "x-codex-routing-hint").is_none());
    assert_eq!(
        header_value(&hval, "x-codex-turn-state").as_deref(),
        Some("acct_state_1")
    );
    assert_eq!(
        header_value(&hval, "cookie").as_deref(),
        Some("__cf_bm=abc; __oailb=node1")
    );

    // 2. 非成对 Codex 头（如伪造 UA 但无匹配 originator）回退默认 codex_cli_rs
    let fallback_hdrs = auth_headers_with_context(
        &json!([
            header("originator", "custom_app"),
            header("user-agent", "codex_cli_rs/0.150.0 (Linux)")
        ]),
        &CodexHeaderCtx {
            access_token: "at_1",
            account_id: None,
            client_version: "0.179.0",
            expect_sse: true,
            prompt_cache_key: None,
            model: Some("gpt-5.4"),
            service_tier: None,
            turn_state: None,
            cookie_header: None,
        },
    );
    let fb_val = Value::Array(fallback_hdrs);
    assert_eq!(
        header_value(&fb_val, "originator").as_deref(),
        Some("codex_cli_rs")
    );
    assert_eq!(
        header_value(&fb_val, "x-codex-routing-hint").as_deref(),
        Some("model=gpt-5.4")
    );

    // 3. Sticky Cookie Jar 与 Turn State TTL / 隔离测试
    let resp_headers = json!([
        header("set-cookie", "__oailb=lb_a; Path=/; HttpOnly; Max-Age=3600"),
        header("set-cookie", "cf_chl_rc_ni=xyz; Path=/"),
        header("set-cookie", "session_secret=must_drop; Path=/")
    ]);
    let updates = extract_allowed_set_cookies(&resp_headers, 1_000);
    assert_eq!(updates.len(), 2);
    let jar = merge_cookie_jar(&Value::Null, &updates, 1_000);
    assert_eq!(
        render_cookie_header(&jar, 1_500).as_deref(),
        Some("__oailb=lb_a; cf_chl_rc_ni=xyz")
    );
    // __oailb 在 4_600 过期，仅剩 cf_chl_rc_ni
    assert_eq!(
        render_cookie_header(&jar, 5_000).as_deref(),
        Some("cf_chl_rc_ni=xyz")
    );
    // Max-Age=0 删除对应 Cookie
    let del_updates = extract_allowed_set_cookies(
        &json!([header("set-cookie", "cf_chl_rc_ni=; Max-Age=0")]),
        5_000,
    );
    let jar2 = merge_cookie_jar(&jar, &del_updates, 5_000);
    assert!(render_cookie_header(&jar2, 5_001).is_none());

    // Turn state：仅放行本账号记录的 state，拒绝外来 state，超 2h TTL 失效
    let tk = extract_turn_key(
        &json!([header("session-id", "thr_1")]),
        &json!({"client_metadata": {"turn_id": "turn_9"}}),
        None,
    )
    .expect("turn key");
    let store = record_turn_state(&Value::Null, Some(&tk), "state_ok", 1_000);
    assert_eq!(
        resolve_turn_state(&store, Some("foreign_other_acct"), Some(&tk), 1_200).as_deref(),
        Some("state_ok")
    );
    assert_eq!(
        resolve_turn_state(&store, Some("state_ok"), None, 1_200).as_deref(),
        Some("state_ok")
    );
    assert!(resolve_turn_state(&store, Some("foreign_other_acct"), None, 1_200).is_none());
    assert!(resolve_turn_state(&store, Some("state_ok"), Some(&tk), 1_000 + 7_201).is_none());
}
