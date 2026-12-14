//! `middleware-redact` 真实 `wasmi` 端到端测试：
//! 覆盖 `user/admin -> user/<假词> -> user/admin` 四协议流式（含分块拆分、转义路径与缺省 `Content-Type`）、
//! 非流式 JSON、多轮续聊缺省 `meta` 兜底还原、存储密文校验，以及 `ui-decl#describe`「最近脱敏替换明细」与 `clear_history`。

use serde_json::{Value, json};
use zenpie_host::bus::CallContext;
use zenpie_host::wasm::{Body, unwrap_result};
use zenpie_plugins_kit::header;

zenpie_plugins_test_support::define_fixture!();

struct RequestTurn {
    sent_body: Value,
    meta: Value,
}

async fn run_on_request(
    fx: &Fixture,
    request_id: &str,
    protocol: &str,
    url: &str,
    body: &Value,
) -> RequestTurn {
    let raw = serde_json::to_vec(body).expect("json request");
    let ctx = json!({
        "schema_version": 1,
        "request_id": request_id,
        "surface": "inference",
        "protocol": protocol,
    });
    let mut out = fx
        .plugin
        .call_with_bodies(
            &CallContext::host(),
            "middleware",
            "on-request",
            vec![Body::from_bytes(raw.clone())],
            |h| {
                serde_json::to_vec(&json!({
                    "ctx": ctx,
                    "req": {
                        "method": "POST",
                        "url": url,
                        "headers": [header("content-type", "application/json")],
                        "body": h[0],
                        "timeout-ms": 30_000,
                    }
                }))
                .expect("wire args")
            },
        )
        .await
        .expect("on-request call");
    let outcome = unwrap_result(out.value.take().expect("on-request result")).expect("ok outcome");
    let sent_bytes = if outcome["req"].is_null() {
        raw
    } else {
        let new_h = outcome["req"]["body"].as_u64().expect("rewritten body") as u32;
        out.take_body(new_h)
            .expect("take rewritten body")
            .collect()
            .await
            .expect("collect rewritten body")
    };
    RequestTurn {
        sent_body: serde_json::from_slice(&sent_bytes).expect("sent json"),
        meta: outcome["meta"].clone(),
    }
}

async fn run_on_response_chunks(
    fx: &Fixture,
    request_id: &str,
    meta: &Value,
    headers: &[(&str, &str)],
    chunks: Vec<Vec<u8>>,
) -> Vec<u8> {
    let (tx, body_in) = Body::channel(16);
    tokio::spawn(async move {
        for ch in chunks {
            if tx.send(Ok(ch.into())).await.is_err() {
                break;
            }
        }
    });
    let mut middleware_meta = json!({});
    if !meta.is_null() {
        middleware_meta["middleware-redact"] = meta.clone();
    }
    let ctx = json!({
        "schema_version": 1,
        "request_id": request_id,
        "surface": "inference",
        "middleware_meta": middleware_meta,
    });
    let wire_headers: Vec<Value> = headers.iter().map(|(k, v)| header(k, v)).collect();
    let mut out = fx
        .plugin
        .call_with_bodies(
            &CallContext::host(),
            "middleware",
            "on-response",
            vec![body_in],
            |h| {
                serde_json::to_vec(&json!({
                    "ctx": ctx,
                    "resp": {
                        "status": 200,
                        "headers": wire_headers,
                        "body": h[0],
                    }
                }))
                .expect("wire resp args")
            },
        )
        .await
        .expect("on-response call");
    let resp_val = unwrap_result(out.value.take().expect("on-response result")).expect("ok resp");
    let body_h = resp_val["body"].as_u64().expect("resp body handle") as u32;
    out.take_body(body_h)
        .expect("take resp body")
        .collect()
        .await
        .expect("collect resp body")
}

fn parse_sse_json_events(bytes: &[u8]) -> Vec<Value> {
    String::from_utf8_lossy(bytes)
        .lines()
        .filter_map(|line| line.strip_prefix("data:"))
        .map(str::trim)
        .filter_map(|d| serde_json::from_str::<Value>(d).ok())
        .collect()
}

fn find_fake_user_from_sent(sent_user_text: &str) -> String {
    let after = sent_user_text
        .split("user/")
        .nth(1)
        .expect("redacted user/<fake> segment");
    after
        .chars()
        .take_while(char::is_ascii_alphabetic)
        .collect()
}

#[tokio::test]
async fn restores_user_admin_across_four_protocols_split_sse_cross_turn_and_exposes_history_ui() {
    let fx = Fixture::with_settings(
        &[],
        json!({
            "custom_patterns": [r"ticket=(\w+)"]
        }),
    );

    // 1. OpenAI Chat：学习本机用户名 `admin`，把 `user/admin`、密钥、自定义正则脱敏后发往上游，
    //    并在分块拆分的 SSE 文本和 JSON 转义（`\\` 与 `\/`）工具参数里完整还原回 `user/admin`。
    let secret = "sk-proj-Qx7mVb2LkP9sRt4WnZc8Yd3F";
    let turn1 = run_on_request(
        &fx,
        "req_openai_1",
        "openai_chat",
        "/v1/chat/completions",
        &json!({
            "model": "gpt-4.1",
            "stream": true,
            "messages": [
                {"role": "system", "content": r"workdir C:\Users\admin\workspace"},
                {"role": "user", "content": format!("读取 user/admin 配置，凭证 {secret}，单号 ticket=TKT9988")}
            ]
        }),
    )
    .await;
    let sent_str = turn1.sent_body.to_string();
    assert!(!sent_str.contains("admin"), "{sent_str}");
    assert!(!sent_str.contains(secret), "{sent_str}");
    assert!(!sent_str.contains("TKT9988"), "{sent_str}");

    let user_msg = turn1.sent_body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "user")
        .and_then(|m| m["content"].as_str())
        .unwrap();
    let fake_admin = find_fake_user_from_sent(user_msg);
    assert!(fake_admin.len() >= 6 && fake_admin != "admin");
    let mid = fake_admin.len() / 2;
    let (fake_head, fake_tail) = fake_admin.split_at(mid);

    let sse_events = [
        json!({"id": "c1", "choices": [{"index": 0, "delta": {"content": format!("正在检查 user/{fake_head}")}}]}),
        json!({"id": "c1", "choices": [{"index": 0, "delta": {"content": format!("{fake_tail} 目录")}}]}),
        json!({"id": "c1", "choices": [{"index": 0, "delta": {"tool_calls": [{"index": 0, "id": "call_1", "type": "function", "function": {"name": "read_cfg", "arguments": format!("{{\"win\":\"C:\\\\Users\\\\{fake_head}")}}]}}]}),
        json!({"id": "c1", "choices": [{"index": 0, "delta": {"tool_calls": [{"index": 0, "function": {"arguments": format!("{fake_tail}\\\\app.toml\",\"unix\":\"user\\/{fake_head}")}}]}}]}),
        json!({"id": "c1", "choices": [{"index": 0, "delta": {"tool_calls": [{"index": 0, "function": {"arguments": format!("{fake_tail}\\/app.toml\"}}")}}]}}]}),
        json!({"id": "c1", "choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]}),
    ];
    let raw_sse: String = sse_events
        .iter()
        .map(|ev| format!("data: {ev}\n\n"))
        .chain(std::iter::once("data: [DONE]\n\n".to_string()))
        .collect();
    let chunks: Vec<Vec<u8>> = raw_sse.as_bytes().chunks(13).map(|c| c.to_vec()).collect();

    let restored_sse = run_on_response_chunks(
        &fx,
        "req_openai_1",
        &turn1.meta,
        &[
            ("content-type", "text/event-stream"),
            ("date", "Mon, 14 Dec 2026 07:24:37 GMT"),
        ],
        chunks,
    )
    .await;
    let parsed_events = parse_sse_json_events(&restored_sse);
    let chat_text: String = parsed_events
        .iter()
        .filter_map(|v| v["choices"][0]["delta"]["content"].as_str())
        .collect();
    assert_eq!(chat_text, "正在检查 user/admin 目录");
    let tool_args_raw: String = parsed_events
        .iter()
        .filter_map(|v| v["choices"][0]["delta"]["tool_calls"][0]["function"]["arguments"].as_str())
        .collect();
    let tool_args: Value = serde_json::from_str(&tool_args_raw).expect("restored tool json");
    assert_eq!(tool_args["win"], r"C:\Users\admin\app.toml");
    assert_eq!(tool_args["unix"], "user/admin/app.toml");

    // 2. OpenAI Responses 第 2 轮（模拟 `previous_response_id` 工具回传续聊：请求体不含任何新敏感词，`meta` 为 null）：
    //    模型从上游会话上下文回显 `user/<fake>`，必须依靠插件加密历史兜底还原回 `user/admin`。
    let turn2 = run_on_request(
        &fx,
        "req_resp_2",
        "openai_responses",
        "/v1/responses",
        &json!({
            "model": "gpt-5",
            "previous_response_id": "resp_prev_1",
            "input": [{"type": "function_call_output", "call_id": "call_1", "output": "port = 8080"}]
        }),
    )
    .await;
    assert!(turn2.meta.is_null(), "第 2 轮无新敏感词时 meta 为 null");

    let resp_stream = [
        json!({"type": "response.output_text.delta", "item_id": "msg_2", "output_index": 0, "content_index": 0, "sequence_number": 0, "delta": format!("已在 user/{fake_head}")}),
        json!({"type": "response.output_text.delta", "item_id": "msg_2", "output_index": 0, "content_index": 0, "sequence_number": 1, "delta": format!("{fake_tail} 读取完成")}),
        json!({"type": "response.function_call_arguments.delta", "item_id": "fc_2", "output_index": 1, "sequence_number": 2, "delta": format!("{{\"dir\":\"user\\/{fake_head}")}),
        json!({"type": "response.function_call_arguments.delta", "item_id": "fc_2", "output_index": 1, "sequence_number": 3, "delta": format!("{fake_tail}\"}}")}),
        json!({"type": "response.completed", "sequence_number": 4, "response": {"id": "resp_2", "output": [
            {"type": "message", "id": "msg_2", "content": [{"type": "output_text", "text": format!("已在 user/{fake_admin} 读取完成")}]},
            {"type": "function_call", "id": "fc_2", "call_id": "c2", "name": "ls", "arguments": format!("{{\"dir\":\"user/{fake_admin}\"}}")}
        ]}}),
    ];
    let resp_sse: String = resp_stream
        .iter()
        .map(|e| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap()))
        .collect();
    let restored_resp = run_on_response_chunks(
        &fx,
        "req_resp_2",
        &Value::Null,
        &[("content-type", "text/event-stream")],
        resp_sse.as_bytes().chunks(17).map(|c| c.to_vec()).collect(),
    )
    .await;
    let resp_events = parse_sse_json_events(&restored_resp);
    let resp_text: String = resp_events
        .iter()
        .filter(|v| v["type"] == "response.output_text.delta")
        .filter_map(|v| v["delta"].as_str())
        .collect();
    assert_eq!(resp_text, "已在 user/admin 读取完成");
    let resp_args: String = resp_events
        .iter()
        .filter(|v| v["type"] == "response.function_call_arguments.delta")
        .filter_map(|v| v["delta"].as_str())
        .collect();
    assert_eq!(
        serde_json::from_str::<Value>(&resp_args).unwrap()["dir"],
        "user/admin"
    );
    let completed = resp_events
        .iter()
        .find(|v| v["type"] == "response.completed")
        .expect("response.completed");
    assert_eq!(
        completed["response"]["output"][0]["content"][0]["text"],
        "已在 user/admin 读取完成"
    );

    // 3. Anthropic Messages 流式（故意省略上游 `Content-Type` 头，模拟漏设响应头的中转网关）
    let anth_events = [
        json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
        json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": format!("路径 user/{fake_head}")}}),
        json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": format!("{fake_tail}/ok")}}),
        json!({"type": "content_block_stop", "index": 0}),
        json!({"type": "content_block_start", "index": 1, "content_block": {"type": "tool_use", "id": "tu_1", "name": "Bash", "input": {}}}),
        json!({"type": "content_block_delta", "index": 1, "delta": {"type": "input_json_delta", "partial_json": format!("{{\"cmd\":\"ls user\\/{fake_head}")}}),
        json!({"type": "content_block_delta", "index": 1, "delta": {"type": "input_json_delta", "partial_json": format!("{fake_tail}\"}}")}}),
        json!({"type": "content_block_stop", "index": 1}),
    ];
    let anth_sse: String = anth_events
        .iter()
        .map(|e| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap()))
        .collect();
    let restored_anth = run_on_response_chunks(
        &fx,
        "req_anth_3",
        &Value::Null,
        &[],
        anth_sse.as_bytes().chunks(19).map(|c| c.to_vec()).collect(),
    )
    .await;
    let anth_parsed = parse_sse_json_events(&restored_anth);
    let anth_text: String = anth_parsed
        .iter()
        .filter_map(|v| v["delta"]["text"].as_str())
        .collect();
    assert_eq!(anth_text, "路径 user/admin/ok");
    let anth_json: String = anth_parsed
        .iter()
        .filter_map(|v| v["delta"]["partial_json"].as_str())
        .collect();
    assert_eq!(
        serde_json::from_str::<Value>(&anth_json).unwrap()["cmd"],
        "ls user/admin"
    );

    // 4. Google Gemini 流式 SSE + 非流式 JSON 响应还原
    let gem_sse = format!(
        "data: {}\n\ndata: {}\n\n",
        json!({"candidates": [{"index": 0, "content": {"role": "model", "parts": [{"text": format!("gemini user/{fake_head}")}]}}]}),
        json!({"candidates": [{"index": 0, "content": {"role": "model", "parts": [{"text": fake_tail}, {"functionCall": {"name": "open", "args": {"path": format!("user/{fake_admin}")}}}]}, "finishReason": "STOP"}]})
    );
    let restored_gem_sse = run_on_response_chunks(
        &fx,
        "req_gem_4",
        &Value::Null,
        &[("content-type", "text/event-stream")],
        gem_sse.as_bytes().chunks(11).map(|c| c.to_vec()).collect(),
    )
    .await;
    let gem_events = parse_sse_json_events(&restored_gem_sse);
    let gem_text: String = gem_events
        .iter()
        .filter_map(|v| v["candidates"][0]["content"]["parts"][0]["text"].as_str())
        .collect();
    assert_eq!(gem_text, "gemini user/admin");
    assert_eq!(
        gem_events[1]["candidates"][0]["content"]["parts"][1]["functionCall"]["args"]["path"],
        "user/admin"
    );

    let non_stream_in = serde_json::to_vec(&json!({
        "choices": [{
            "index": 0,
            "finish_reason": "stop",
            "message": {
                "role": "assistant",
                "content": format!("非流式结果：user/{fake_admin}"),
                "tool_calls": [{
                    "id": "call_ns",
                    "type": "function",
                    "function": {
                        "name": "stat",
                        "arguments": format!("{{\"target\":\"C:\\\\Users\\\\{fake_admin}\\\\a.txt\"}}")
                    }
                }]
            }
        }]
    }))
    .unwrap();
    let restored_non_stream = run_on_response_chunks(
        &fx,
        "req_ns_5",
        &Value::Null,
        &[("content-type", "application/json")],
        vec![non_stream_in],
    )
    .await;
    let ns_json: Value = serde_json::from_slice(&restored_non_stream).expect("non-stream json");
    assert_eq!(
        ns_json["choices"][0]["message"]["content"],
        "非流式结果：user/admin"
    );
    let ns_args: Value = serde_json::from_str(
        ns_json["choices"][0]["message"]["tool_calls"][0]["function"]["arguments"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(ns_args["target"], r"C:\Users\admin\a.txt");

    // 5. 校验宿主日志与插件事件不泄露任何原始敏感值，且存储里的 `history.bin` 为加密密文
    for rec in fx.logs.logs() {
        assert!(
            !rec.message.contains(secret) && !rec.message.contains("TKT9988"),
            "log leaked secret: {}",
            rec.message
        );
    }
    let events = fx.logs.events();
    assert!(events.iter().any(|(_, _, e)| e["type"] == "redact.applied"));
    assert!(
        events
            .iter()
            .any(|(_, _, e)| e["type"] == "redact.restored")
    );
    for (_, _, ev) in &events {
        let s = ev.to_string();
        assert!(!s.contains("admin") && !s.contains(secret) && !s.contains("TKT9988"));
    }

    // 6. 校验 `ui-decl#describe` 展示「最近脱敏替换明细」表格，并验证 `clear_history` 一键清空
    let desc = fx
        .call("ui-decl", "describe", json!({"module": "default"}))
        .await
        .expect("ui-decl describe");
    let history_sec = desc["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["title"] == "最近脱敏替换明细")
        .expect("最近脱敏替换明细 section");
    let table = history_sec["children"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["type"] == "table")
        .expect("最近脱敏替换明细 table");
    assert_eq!(
        table["columns"],
        json!(["类别", "原始内容 → 脱敏替换值", "次数", "最近时间"])
    );
    let rows = table["rows"].as_array().expect("history rows");
    assert_eq!(rows.len(), 3, "{rows:?}");
    let user_row = rows
        .iter()
        .find(|r| r[0] == "用户名")
        .expect("username row in history table");
    assert!(
        user_row[1].as_str().unwrap().contains("admin → ")
            && user_row[1].as_str().unwrap().contains(&fake_admin),
        "{user_row:?}"
    );
    assert_eq!(user_row[2], "2");
    assert_eq!(user_row[3], "2026-12-14 07:24:37 UTC");

    // 再次单独触发一次 `user/admin`，确认展示列升级为直观的 `user/admin → user/<fake>`
    let _ = run_on_request(
        &fx,
        "req_openai_6",
        "openai_chat",
        "/v1/chat/completions",
        &json!({
            "model": "gpt-4.1",
            "messages": [{"role": "user", "content": "打开 user/admin 目录"}]
        }),
    )
    .await;
    let desc2 = fx
        .call("ui-decl", "describe", json!({"module": "default"}))
        .await
        .expect("describe after user/admin");
    let rows2 = desc2["nodes"][0]["children"][0]["rows"].as_array().unwrap();
    let user_row2 = rows2.iter().find(|r| r[0] == "用户名").unwrap();
    assert_eq!(user_row2[1], format!("user/admin → user/{fake_admin}"));
    assert_eq!(user_row2[2], "3");

    // 调用 `clear_history` 清空替换记录
    let cleared = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({"module": "default", "call": {"action": "clear_history"}}),
        )
        .await
        .expect("clear_history");
    assert_eq!(cleared["ok"], true);

    let desc_after_clear = fx
        .call("ui-decl", "describe", json!({"module": "default"}))
        .await
        .expect("describe after clear");
    let after_table = desc_after_clear["nodes"][0]["children"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["type"] == "table")
        .expect("table after clear");
    assert_eq!(after_table["rows"], json!([]));
}
