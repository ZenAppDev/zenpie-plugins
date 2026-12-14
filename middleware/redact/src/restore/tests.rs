use super::*;

const PH: &str = "{{SECRET_k3j9x0aa}}";
const SECRET: &str = "sk-test-Wq8Lm2Rv5Tz7Yb1Nc4Hd6Fj";
const FAKE: &str = "qhrvxkpm";
const USER: &str = "zorblax";

fn table() -> Restore {
    Restore::new([
        (PH.to_string(), SECRET.to_string()),
        (FAKE.to_string(), USER.to_string()),
        ("{{IP_aa00bb11}}".to_string(), "10.4.5.6".to_string()),
    ])
}

fn sse(events: &[Value]) -> String {
    events
        .iter()
        .map(|e| format!("data: {e}\n\n"))
        .collect::<String>()
}

/// 把 SSE 字节流按任意大小切块喂进去，返回输出。
fn run_sse(input: &str, chunk: usize) -> (String, u64) {
    let r = table();
    let mut s = Sse::new(&r);
    let mut out = Vec::new();
    for c in input.as_bytes().chunks(chunk) {
        s.push(c, &mut out);
    }
    s.finish(&mut out);
    (String::from_utf8(out).unwrap(), s.miss())
}

fn data_lines(out: &str) -> Vec<Value> {
    out.lines()
        .filter_map(|l| l.strip_prefix("data: "))
        .filter_map(|d| serde_json::from_str(d).ok())
        .collect()
}

#[test]
fn restores_text_and_words() {
    let r = table();
    let mut miss = 0;
    assert_eq!(
        r.text(
            &format!("key {PH} at /Users/{FAKE}/x, {FAKE}s {{{{SECRET_zzzzzzzz}}}}"),
            false,
            &mut miss
        ),
        format!("key {SECRET} at /Users/{USER}/x, {FAKE}s {{{{SECRET_zzzzzzzz}}}}")
    );
    assert_eq!(miss, 1);
}

#[test]
fn json_context_escapes_original_and_sees_escapes_as_boundaries() {
    let r = Restore::new([
        (FAKE.to_string(), r#"a"b\c"#.to_string()),
        (PH.to_string(), SECRET.to_string()),
    ]);
    let mut miss = 0;
    assert_eq!(
        r.text(
            &format!(r#"{{"p":"x\n{FAKE}","k":"{PH}"}}"#),
            true,
            &mut miss
        ),
        format!(r#"{{"p":"x\na\"b\\c","k":"{SECRET}"}}"#)
    );
}

#[test]
fn anthropic_stream_restores_placeholder_split_across_events() {
    let deltas = [
        "Your key is {",
        "{SECRET_k3",
        "j9x0aa}",
        "} and home /Users/qhr",
        "vxkpm/ ok",
    ];
    let mut events = vec![
        json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
    ];
    events.extend(deltas.iter().map(
        |t| json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": t}}),
    ));
    events.push(json!({"type": "content_block_stop", "index": 0}));
    let input = sse(&events);
    for chunk in [1, 7, 64, 4096] {
        let (out, miss) = run_sse(&input, chunk);
        let text: String = data_lines(&out)
            .iter()
            .filter_map(|v| v["delta"]["text"].as_str().map(str::to_string))
            .collect();
        assert_eq!(
            text,
            format!("Your key is {SECRET} and home /Users/{USER}/ ok"),
            "chunk={chunk}"
        );
        assert_eq!(miss, 0);
    }
}

#[test]
fn anthropic_tool_input_json_is_restored_with_escaping() {
    let r = Restore::new([(FAKE.to_string(), r"C:\Users\zorblax".to_string())]);
    // 最后一段以假词前缀 "q" 结尾，会被扣住，直到 message_delta 前补发
    let parts = [r#"{"path": "qhr"#, r#"vxkpm\\notes", "n": "q"#];
    let mut events = vec![
        json!({"type": "content_block_start", "index": 1, "content_block": {"type": "tool_use", "id": "toolu_1", "name": "Read", "input": {}}}),
    ];
    events.extend(parts.iter().map(
        |t| json!({"type": "content_block_delta", "index": 1, "delta": {"type": "input_json_delta", "partial_json": t}}),
    ));
    // 尾巴在 message_delta 之前补发
    events.push(json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"}}));
    let mut s = Sse::new(&r);
    let mut out = Vec::new();
    s.push(sse(&events).as_bytes(), &mut out);
    s.finish(&mut out);
    let out = String::from_utf8(out).unwrap();
    let json: String = data_lines(&out)
        .iter()
        .filter_map(|v| v["delta"]["partial_json"].as_str().map(str::to_string))
        .collect();
    let input: Value = serde_json::from_str(&format!("{json}\"}}")).unwrap();
    assert_eq!(input["path"], r"C:\Users\zorblax\notes");
    assert_eq!(input["n"], "q");
    let synth = out.find("event: content_block_delta").unwrap();
    assert!(synth < out.find("message_delta").unwrap());
}

#[test]
fn openai_stream_restores_content_and_tool_arguments() {
    let base =
        json!({"id": "chatcmpl-1", "object": "chat.completion.chunk", "created": 1, "model": "m"});
    let chunk = |choice: Value| {
        let mut v = base.clone();
        v["choices"] = json!([choice]);
        v
    };
    let events = vec![
        chunk(json!({"index": 0, "delta": {"content": "ip {{IP_aa0"}})),
        chunk(json!({"index": 0, "delta": {"content": "0bb11}} done {"}})),
        chunk(
            json!({"index": 0, "delta": {"tool_calls": [{"index": 0, "id": "call_1", "type": "function", "function": {"name": "run", "arguments": "{\"cmd\":\"cat {{SEC"}}]}}),
        ),
        chunk(
            json!({"index": 0, "delta": {"tool_calls": [{"index": 0, "function": {"arguments": "RET_k3j9x0aa}}\"}"}}]}}),
        ),
        chunk(json!({"index": 0, "delta": {}, "finish_reason": "tool_calls"})),
    ];
    let mut input = sse(&events);
    input.push_str("data: [DONE]\n\n");
    let (out, _) = run_sse(&input, 5);
    let vals = data_lines(&out);
    let content: String = vals
        .iter()
        .filter_map(|v| {
            v["choices"][0]["delta"]["content"]
                .as_str()
                .map(str::to_string)
        })
        .collect();
    assert_eq!(content, "ip 10.4.5.6 done {");
    let args: String = vals
        .iter()
        .filter_map(|v| {
            v["choices"][0]["delta"]["tool_calls"][0]["function"]["arguments"]
                .as_str()
                .map(str::to_string)
        })
        .collect();
    assert_eq!(
        serde_json::from_str::<Value>(&args).unwrap()["cmd"],
        format!("cat {SECRET}")
    );
    // 补发的尾巴在带 finish_reason 的 chunk 之前，[DONE] 原样保留在最后
    let finish_at = vals
        .iter()
        .position(|v| v["choices"][0]["finish_reason"] == "tool_calls")
        .unwrap();
    assert_eq!(finish_at, vals.len() - 1);
    assert!(out.ends_with("data: [DONE]\n\n"));
    assert_eq!(vals[finish_at - 1]["id"], "chatcmpl-1");
}

#[test]
fn custom_placeholder_split_across_tool_argument_chunks() {
    let r = Restore::new([(
        "{{CUSTOM_ab12cd34}}".to_string(),
        r#"pa"ss\word"#.to_string(),
    )]);
    let chunk = |args: &str| json!({"id": "c1", "choices": [{"index": 0, "delta": {"tool_calls": [{"index": 0, "function": {"arguments": args}}]}}]});
    let events = [
        chunk("{\"pw\":\"{{CUS"),
        chunk("TOM_ab1"),
        chunk("2cd34}}\"}"),
        json!({"id": "c1", "choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]}),
    ];
    let mut s = Sse::new(&r);
    let mut out = Vec::new();
    for c in sse(&events).as_bytes().chunks(4) {
        s.push(c, &mut out);
    }
    s.finish(&mut out);
    let args: String = data_lines(&String::from_utf8(out).unwrap())
        .iter()
        .filter_map(|v| {
            v["choices"][0]["delta"]["tool_calls"][0]["function"]["arguments"]
                .as_str()
                .map(str::to_string)
        })
        .collect();
    assert_eq!(
        serde_json::from_str::<Value>(&args).unwrap()["pw"],
        r#"pa"ss\word"#
    );
    assert_eq!(s.miss(), 0);
}

#[test]
fn responses_stream_restores_text_and_arguments_and_keeps_sequence() {
    let full = format!("key {PH} home /Users/{FAKE}");
    let args = r#"{"cmd":"cat {{IP_aa00bb11}}"}"#;
    let text = |d: &str| json!({"type": "response.output_text.delta", "item_id": "msg_1", "output_index": 1, "content_index": 0, "delta": d});
    let arg = |d: &str| json!({"type": "response.function_call_arguments.delta", "item_id": "fc_1", "output_index": 2, "delta": d});
    let mut events = vec![
        json!({"type": "response.created", "response": {"id": "resp_1", "output": []}}),
        json!({"type": "response.reasoning_summary_text.delta", "item_id": "rs_1", "output_index": 0, "delta": PH}),
        text("key {{SEC"),
        text(&format!("RET_k3j9x0aa}}}} home /Users/{}", &FAKE[..4])),
        // 最后一段是完整假词，但后面可能还有字母，会被扣住，直到 done 之前补发
        text(&FAKE[4..]),
        json!({"type": "response.output_text.done", "item_id": "msg_1", "output_index": 1, "content_index": 0, "text": full}),
        json!({"type": "response.output_item.done", "output_index": 1, "item": {"type": "message", "id": "msg_1", "content": [{"type": "output_text", "text": full}]}}),
        arg(&args[..14]),
        arg(&args[14..]),
        json!({"type": "response.function_call_arguments.done", "item_id": "fc_1", "output_index": 2, "arguments": args}),
        json!({"type": "response.completed", "response": {"id": "resp_1", "output": [
            {"type": "reasoning", "id": "rs_1", "summary": [{"type": "summary_text", "text": PH}], "encrypted_content": PH},
            {"type": "message", "id": "msg_1", "content": [{"type": "output_text", "text": full}]},
            {"type": "function_call", "id": "fc_1", "call_id": "c1", "name": "run", "arguments": args}
        ]}}),
    ];
    for (n, e) in events.iter_mut().enumerate() {
        e["sequence_number"] = n.into();
    }
    let input: String = events
        .iter()
        .map(|e| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap()))
        .collect();
    let want = format!("key {SECRET} home /Users/{USER}");
    for chunk in [1, 7, 4096] {
        let (out, miss) = run_sse(&input, chunk);
        let vals = data_lines(&out);
        let of = |t: &'static str| vals.iter().filter(move |v| v["type"] == t);
        let deltas: String = of("response.output_text.delta")
            .map(|v| v["delta"].as_str().unwrap())
            .collect();
        assert_eq!(deltas, want, "chunk={chunk}");
        let arg_text: String = of("response.function_call_arguments.delta")
            .map(|v| v["delta"].as_str().unwrap())
            .collect();
        assert_eq!(
            serde_json::from_str::<Value>(&arg_text).unwrap()["cmd"],
            "cat 10.4.5.6"
        );
        assert_eq!(
            of("response.output_text.done").next().unwrap()["text"],
            want
        );
        assert_eq!(
            of("response.output_item.done").next().unwrap()["item"]["content"][0]["text"],
            want
        );
        let done = of("response.completed").next().unwrap();
        assert_eq!(done["response"]["output"][1]["content"][0]["text"], want);
        assert_eq!(
            done["response"]["output"][2]["arguments"],
            r#"{"cmd":"cat 10.4.5.6"}"#
        );
        // 推理内容原样
        assert_eq!(done["response"]["output"][0]["summary"][0]["text"], PH);
        assert_eq!(done["response"]["output"][0]["encrypted_content"], PH);
        assert_eq!(
            of("response.reasoning_summary_text.delta").next().unwrap()["delta"],
            PH
        );
        // 补发的增量带同一个 item_id 和 SSE 事件名，序号连续递增
        let synth = vals.iter().position(|v| v["delta"] == USER).unwrap();
        assert_eq!(vals[synth]["item_id"], "msg_1");
        assert_eq!(vals[synth + 1]["type"], "response.output_text.done");
        assert!(out.contains(&format!(
            "event: response.output_text.delta\ndata: {}",
            vals[synth]
        )));
        let seq: Vec<u64> = vals
            .iter()
            .map(|v| v["sequence_number"].as_u64().unwrap())
            .collect();
        assert_eq!(
            seq,
            (0..vals.len() as u64).collect::<Vec<_>>(),
            "chunk={chunk}"
        );
        assert_eq!(miss, 0);
    }
}

#[test]
fn gemini_stream_merges_tail_into_final_chunk() {
    let events = vec![
        json!({"candidates": [{"index": 0, "content": {"role": "model", "parts": [{"text": "at /Users/qhrv"}]}}]}),
        json!({"candidates": [{"index": 0, "content": {"role": "model", "parts": [{"text": "xkpm"}]}, "finishReason": "STOP"}]}),
    ];
    let (out, _) = run_sse(&sse(&events), 3);
    let text: String = data_lines(&out)
        .iter()
        .filter_map(|v| {
            v["candidates"][0]["content"]["parts"][0]["text"]
                .as_str()
                .map(str::to_string)
        })
        .collect();
    assert_eq!(text, format!("at /Users/{USER}"));
}

#[test]
fn unfinished_stream_flushes_tail_at_end() {
    let events = [
        json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "cut {{SECRET_k3j9"}}),
    ];
    let (out, _) = run_sse(&sse(&events), 4096);
    let text: String = data_lines(&out)
        .iter()
        .filter_map(|v| v["delta"]["text"].as_str().map(str::to_string))
        .collect();
    assert_eq!(text, "cut {{SECRET_k3j9");
}

#[test]
fn thinking_and_unrelated_events_pass_through_byte_exact() {
    let input = "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"{{SECRET_k3j9x0aa}}\"}}\n\n: ping\n\nevent: ping\ndata: {\"type\": \"ping\"}\n\n";
    let (out, _) = run_sse(input, 9);
    assert_eq!(out, input);
}

#[test]
fn non_streaming_bodies_are_restored() {
    let r = table();
    let mut miss = 0;
    let anthropic = json!({"type": "message", "content": [
        {"type": "text", "text": format!("use {PH}")},
        {"type": "tool_use", "id": "t", "name": "Bash", "input": {"command": format!("ls /home/{FAKE}")}},
        {"type": "thinking", "thinking": PH, "signature": "c2ln"}
    ]});
    let out: Value = serde_json::from_slice(
        &restore_json(&r, anthropic.to_string().as_bytes(), &mut miss).unwrap(),
    )
    .unwrap();
    assert_eq!(out["content"][0]["text"], format!("use {SECRET}"));
    assert_eq!(
        out["content"][1]["input"]["command"],
        format!("ls /home/{USER}")
    );
    assert_eq!(out["content"][2]["thinking"], PH);

    let openai = json!({"choices": [{"index": 0, "finish_reason": "stop", "message": {"role": "assistant", "content": PH,
        "tool_calls": [{"id": "c", "type": "function", "function": {"name": "f", "arguments": format!("{{\"p\":\"{PH}\"}}")}}]}}]});
    let out: Value = serde_json::from_slice(
        &restore_json(&r, openai.to_string().as_bytes(), &mut miss).unwrap(),
    )
    .unwrap();
    assert_eq!(out["choices"][0]["message"]["content"], SECRET);
    let args: Value = serde_json::from_str(
        out["choices"][0]["message"]["tool_calls"][0]["function"]["arguments"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(args["p"], SECRET);

    let responses = json!({"object": "response", "output": [
        {"type": "reasoning", "summary": [{"type": "summary_text", "text": PH}], "encrypted_content": PH},
        {"type": "message", "content": [{"type": "output_text", "text": format!("at /Users/{FAKE}")}]},
        {"type": "function_call", "name": "f", "arguments": format!("{{\"p\":\"{PH}\"}}")}
    ]});
    let out: Value = serde_json::from_slice(
        &restore_json(&r, responses.to_string().as_bytes(), &mut miss).unwrap(),
    )
    .unwrap();
    assert_eq!(out["output"][0]["summary"][0]["text"], PH);
    assert_eq!(out["output"][0]["encrypted_content"], PH);
    assert_eq!(
        out["output"][1]["content"][0]["text"],
        format!("at /Users/{USER}")
    );
    let args: Value =
        serde_json::from_str(out["output"][2]["arguments"].as_str().unwrap()).unwrap();
    assert_eq!(args["p"], SECRET);

    let gemini = json!([
        {"candidates": [{"content": {"parts": [{"text": "a {{IP_aa"}]}}]},
        {"candidates": [{"content": {"parts": [{"text": "00bb11}}"}, {"functionCall": {"name": "f", "args": {"h": PH}}}]}, "finishReason": "STOP"}]}
    ]);
    let out: Value = serde_json::from_slice(
        &restore_json(&r, gemini.to_string().as_bytes(), &mut miss).unwrap(),
    )
    .unwrap();
    assert_eq!(out[0]["candidates"][0]["content"]["parts"][0]["text"], "a ");
    assert_eq!(
        out[1]["candidates"][0]["content"]["parts"][0]["text"],
        "10.4.5.6"
    );
    assert_eq!(
        out[1]["candidates"][0]["content"]["parts"][1]["functionCall"]["args"]["h"],
        SECRET
    );
    assert_eq!(miss, 0);
}

#[test]
fn holdback_only_keeps_possible_prefixes() {
    let r = table();
    assert_eq!(r.hold_from("abc {{SEC", false), 4);
    assert_eq!(r.hold_from("abc {", false), 4);
    assert_eq!(r.hold_from("abc {x", false), 6);
    assert_eq!(r.hold_from("abc qhr", false), 4);
    assert_eq!(r.hold_from("abc hello", false), 9);
    assert_eq!(r.hold_from(r"abc \", true), 4);
    assert_eq!(r.hold_from(r"abc \nqhr", true), 6);
    assert_eq!(r.hold_from(r#"{"path":"C:\\Users\\qhr"#, true), 20);
    assert_eq!(r.hold_from(r#"{"path":"\/Users\/qhr"#, true), 18);
    assert_eq!(r.hold_from(r#"{"path":"\u002fqhr"#, true), 15);
    assert_eq!(r.hold_from(r#"{"path":"\u00"#, true), 9);
    assert_eq!(r.hold_from("url user%2Fqhr", false), 11);
    assert_eq!(r.hold_from("url user%2", false), 8);
}

#[test]
fn windows_and_escaped_paths_split_across_tool_chunks_are_restored() {
    let r = Restore::new([
        ("xadfasfasf".to_string(), "admin".to_string()),
        (PH.to_string(), SECRET.to_string()),
    ]);
    // OpenAI Chat 流式：包含顶层额外 `type` 字段、Windows `\\` 跨块拆分、JSON `\/` 转义、`\u002f` 跨块拆分与 URL `%2F` 跨块拆分
    let mk_chunk = |choice: Value| {
        json!({
            "id": "chatcmpl-win",
            "type": "chat.completion.chunk",
            "object": "chat.completion.chunk",
            "choices": [choice]
        })
    };
    let events = vec![
        mk_chunk(json!({"index": 0, "delta": {"content": "目录 user/xadf"}})),
        mk_chunk(json!({"index": 0, "delta": {"content": "asfasf 与 User/Xadfas"}})),
        mk_chunk(json!({"index": 0, "delta": {"content": "fasf 以及 url=user%2"}})),
        mk_chunk(json!({"index": 0, "delta": {"content": "Fxadfasfasf/ok"}})),
        mk_chunk(json!({
            "index": 0,
            "delta": {"tool_calls": [{
                "index": 0,
                "id": "call_win",
                "type": "function",
                "function": {
                    "name": "read_file",
                    "arguments": "{\"win\":\"C:\\\\Users\\\\xadf"
                }
            }]}
        })),
        mk_chunk(json!({
            "index": 0,
            "delta": {"tool_calls": [{
                "index": 0,
                "function": {
                    "arguments": "asfasf\\\\cfg.json\",\"unix\":\"user\\/xadf"
                }
            }]}
        })),
        mk_chunk(json!({
            "index": 0,
            "delta": {"tool_calls": [{
                "index": 0,
                "function": {
                    "arguments": "asfasf\\/a\",\"uni\":\"\\u00"
                }
            }]}
        })),
        mk_chunk(json!({
            "index": 0,
            "delta": {"tool_calls": [{
                "index": 0,
                "function": {
                    "arguments": "2fUsers\\u002fxadfasfasf\",\"k\":\"{{ secret_k3j9x0aa }}\"}"
                }
            }]}
        })),
        mk_chunk(json!({"index": 0, "delta": {}, "finish_reason": "tool_calls"})),
    ];
    let mut raw_sse = sse(&events);
    raw_sse.push_str("data: [DONE]\n\n");

    for step in [1, 5, 31, 4096] {
        let mut s = Sse::new(&r);
        let mut out = Vec::new();
        for c in raw_sse.as_bytes().chunks(step) {
            s.push(c, &mut out);
        }
        s.finish(&mut out);
        let text_out = String::from_utf8(out).unwrap();
        let vals = data_lines(&text_out);
        let content: String = vals
            .iter()
            .filter_map(|v| {
                v["choices"][0]["delta"]["content"]
                    .as_str()
                    .map(str::to_string)
            })
            .collect();
        assert_eq!(
            content, "目录 user/admin 与 User/admin 以及 url=user%2Fadmin/ok",
            "step={step}"
        );
        let args_str: String = vals
            .iter()
            .filter_map(|v| {
                v["choices"][0]["delta"]["tool_calls"][0]["function"]["arguments"]
                    .as_str()
                    .map(str::to_string)
            })
            .collect();
        let parsed_args: Value = serde_json::from_str(&args_str).expect("valid tool json");
        assert_eq!(parsed_args["win"], r"C:\Users\admin\cfg.json");
        assert_eq!(parsed_args["unix"], "user/admin/a");
        assert_eq!(parsed_args["uni"], "/Users/admin");
        assert_eq!(parsed_args["k"], SECRET);
        assert_eq!(s.miss(), 0);
        assert!(s.restored() >= 7);
    }
}

#[test]
fn gemini_flushes_held_text_before_function_call_part() {
    let r = Restore::new([("xadfasfasf".to_string(), "admin".to_string())]);
    let events = vec![
        json!({"candidates": [{"index": 0, "content": {"role": "model", "parts": [{"text": "checking user/xadfasfasf"}]}}]}),
        json!({"candidates": [{"index": 0, "content": {"role": "model", "parts": [{"functionCall": {"name": "ls", "args": {"dir": "user/xadfasfasf"}}}]}}]}),
        json!({"candidates": [{"index": 0, "finishReason": "STOP"}]}),
    ];
    let mut s = Sse::new(&r);
    let mut out = Vec::new();
    for c in sse(&events).as_bytes().chunks(7) {
        s.push(c, &mut out);
    }
    s.finish(&mut out);
    let vals = data_lines(&String::from_utf8(out).unwrap());
    let mut timeline = Vec::new();
    for v in &vals {
        if let Some(parts) = v["candidates"][0]["content"]["parts"].as_array() {
            for p in parts {
                if let Some(t) = p["text"].as_str()
                    && !t.is_empty()
                {
                    timeline.push(format!("text:{t}"));
                }
                if let Some(fc) = p.get("functionCall") {
                    timeline.push(format!("call:{}", fc["args"]["dir"].as_str().unwrap()));
                }
            }
        }
    }
    assert_eq!(
        timeline,
        ["text:checking user/", "text:admin", "call:user/admin"]
    );
}
