//! `provider-codex` 协议兼容性与边界场景的真实 `wasmi` 端到端测试。

use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::json;
use zenpie_plugins_kit::b64url_encode;
use zenpie_plugins_test_support::Reply;

zenpie_plugins_test_support::define_fixture!();

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock")
        .as_secs()
}

fn fake_jwt(account_id: &str, email: &str, plan_type: &str) -> String {
    let header = b64url_encode(br#"{"alg":"RS256","typ":"JWT"}"#);
    let payload_obj = json!({
        "exp": now_secs() + 3_600,
        "https://api.openai.com/auth": {
            "chatgpt_account_id": account_id,
            "chatgpt_plan_type": plan_type
        },
        "https://api.openai.com/profile": {
            "email": email
        }
    });
    let payload = b64url_encode(&serde_json::to_vec(&payload_obj).expect("jwt json"));
    format!("{header}.{payload}.signature")
}

#[tokio::test]
async fn stage4_token_exchange_sends_codex_client_headers() {
    let fx = Fixture::new(&[]);
    let pkce_auth = fx
        .provider(
            "authorize",
            json!({"provider-id": "codex", "method": "oauth"}),
        )
        .await
        .expect("authorize pkce");
    assert!(pkce_auth["host_pkce"]["authorization_url"].is_string());
    let state = "st_hdr_test";

    let jwt = fake_jwt("acct-hdr-1", "hdr@example.com", "plus");
    fx.http.push(Reply::json(
        200,
        &json!({
            "access_token": jwt,
            "refresh_token": "rt_hdr_1"
        }),
    ));
    let cb = format!("http://localhost:1455/auth/callback?code=code_hdr&state={state}");
    let input = json!({
        "callback_url": cb,
        "code_verifier": "host_verifier_hdr",
    })
    .to_string();
    let _cred = fx
        .provider(
            "finish",
            json!({"provider-id": "codex", "auth-id": state, "input": input}),
        )
        .await
        .expect("finish pkce");

    let sent = fx.http.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].url, "https://auth.openai.com/oauth/token");
    assert_eq!(sent[0].header("originator"), Some("codex_cli_rs"));
    assert_eq!(sent[0].header("version"), Some("0.179.0"));
    assert!(
        sent[0]
            .header("user-agent")
            .expect("ua")
            .starts_with("codex_cli_rs/0.179.0")
    );
}

#[tokio::test]
async fn stage4_sticky_turn_state_cookies_and_full_request_compat_pipeline() {
    let jwt = fake_jwt("acct-compat-1", "compat@example.com", "pro");
    let stored = json!({
        "auth_type": "oauth",
        "access_token": jwt,
        "refresh_token": "rt_compat_1",
        "account_id": "acct-compat-1"
    })
    .to_string();
    let fx = Fixture::new(&[("codex", stored.as_str())]);

    // 1. 拉取模型目录：验证按 priority 升序排序 + instructions_template 优先缓存
    fx.http.push(Reply::json(
        200,
        &json!({
            "models": [
                {
                    "slug": "gpt-6.2-astra",
                    "display_name": "GPT-6.2 Astra",
                    "priority": 10,
                    "base_instructions": "old base",
                    "model_messages": { "instructions_template": "Official Astra Template" }
                },
                {
                    "slug": "gpt-5.4",
                    "display_name": "GPT-5.4",
                    "priority": 1,
                    "base_instructions": "Official 5.4 Base"
                }
            ]
        }),
    ));
    let models = fx
        .provider("models", json!({"provider-id": "codex", "cred": {}}))
        .await
        .expect("models ok");
    assert_eq!(models[0]["id"], "gpt-5.4");
    assert_eq!(models[1]["id"], "gpt-6.2-astra");

    // 2. 第 1 轮推理（dated snapshot 命中 gpt-6.2-astra 最长前缀 + instructions 下沉 + 工具兼容 + 搜索重放补丁）
    //    响应附带 X-Codex-Turn-State 与白名单/非白名单 Set-Cookie
    let sse_ok = concat!(
        "event: response.completed\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_t1\",\"status\":\"completed\",\"output\":[{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"ok\"}]}]}}\n\n"
    );
    fx.http.push(
        Reply::sse(&[sse_ok])
            .with_header("x-codex-turn-state", "turn_state_acct1")
            .with_header("set-cookie", "__oailb=lb_node_7; Path=/; Max-Age=3600")
            .with_header("set-cookie", "__cf_bm=cf_token_9; Path=/")
            .with_header("set-cookie", "private_session=must_not_keep; Path=/"),
    );

    let turn1_body = serde_json::to_vec(&json!({
        "model": "gpt-6.2-astra-2026-11-18",
        "stream": false,
        "client_metadata": { "thread_id": "thr_sticky", "turn_id": "turn_42" },
        "reasoning": { "effort": "ultra" },
        "tools": [
            {
                "type": "function",
                "name": "mcp:bad tool",
                "parameters": {
                    "type": "object",
                    "properties": { "a": { "oneOf": [{"type": "string"}, {"type": "number"}] } }
                }
            }
        ],
        "input": [
            {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "search"}]},
            {"type": "web_search_call", "action": {"type": "search", "query": "zenpie"}}
        ]
    }))
    .expect("turn1 json");

    let resp1 = fx
        .inference(
            "codex",
            json!({}),
            "/v1/responses",
            &[
                ("originator", "Codex Desktop"),
                (
                    "user-agent",
                    "Codex Desktop/0.160.0 (Mac OS 26.6.0; arm64) unknown",
                ),
                ("x-codex-turn-state", "untrusted_foreign_state"),
            ],
            &turn1_body,
        )
        .await
        .expect("turn 1 ok");
    assert_eq!(resp1.status, 200);

    // 3. 第 2 轮同 turn 推理：应自动回传 x-codex-turn-state 与白名单 Cookie，且不泄露非白名单 Cookie
    fx.http.push(Reply::sse(&[sse_ok]));
    let turn2_body = serde_json::to_vec(&json!({
        "model": "gpt-6.2-astra-2026-11-18",
        "stream": false,
        "client_metadata": { "thread_id": "thr_sticky", "turn_id": "turn_42" },
        "input": [
            {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "follow up"}]}
        ]
    }))
    .expect("turn2 json");
    let resp2 = fx
        .inference("codex", json!({}), "/v1/responses", &[], &turn2_body)
        .await
        .expect("turn 2 ok");
    assert_eq!(resp2.status, 200);

    let sent = fx.http.sent();
    assert_eq!(sent.len(), 3); // models + turn1 + turn2

    // 验证 turn1：外来的 x-codex-turn-state 被拦掉，Codex Desktop UA 保留并升级到 0.179.0
    assert_eq!(sent[1].header("x-codex-turn-state"), None);
    assert_eq!(sent[1].header("originator"), Some("Codex Desktop"));
    assert_eq!(
        sent[1].header("user-agent"),
        Some("Codex Desktop/0.179.0 (Mac OS 26.6.0; arm64) unknown")
    );
    let sent1_json = sent[1].json();
    assert!(
        sent1_json.get("instructions").is_none(),
        "GPT-6.2+ 顶层 instructions 应下沉为 input[0]"
    );
    assert_eq!(sent1_json["input"][0]["role"], "developer");
    assert_eq!(
        sent1_json["input"][0]["content"][0]["text"],
        "Official Astra Template"
    );
    assert_eq!(sent1_json["reasoning"]["effort"], "max");
    assert_eq!(sent1_json["reasoning"]["summary"], "auto");
    assert_eq!(
        sent1_json["include"],
        json!(["reasoning.encrypted_content"])
    );
    assert_eq!(sent1_json["parallel_tool_calls"], true);
    let sent1_tools = sent1_json["tools"].as_array().expect("tools");
    assert_eq!(sent1_tools.len(), 2);
    assert_eq!(sent1_tools[0]["strict"], false);
    assert!(
        sent1_tools[0]["name"]
            .as_str()
            .unwrap()
            .starts_with("mcp_bad_tool_")
    );
    assert_eq!(
        sent1_tools[1],
        json!({"type": "web_search", "external_web_access": false})
    );

    // 验证 turn2：自动回传本账号记下的 turn_state 与白名单 cookie
    assert_eq!(
        sent[2].header("x-codex-turn-state"),
        Some("turn_state_acct1")
    );
    assert_eq!(
        sent[2].header("cookie"),
        Some("__cf_bm=cf_token_9; __oailb=lb_node_7")
    );
    // 验证模型官方指令已写入持久化存储键（而非仅易失 mem.*）
    assert!(
        fx.storage.read_json("codex.base_instructions").is_some(),
        "官方指令应写入持久化存储键 codex.base_instructions"
    );
}

#[tokio::test]
async fn stage4_tool_name_restoration_compact_cleaning_and_usage_headers() {
    let jwt = fake_jwt("acct-rest-1", "rest@example.com", "plus");
    let stored = json!({
        "auth_type": "oauth",
        "access_token": jwt,
        "refresh_token": "rt_rest_1",
        "account_id": "acct-rest-1"
    })
    .to_string();
    let fx = Fixture::new(&[("codex", stored.as_str())]);

    let clean_name = provider_codex::codex_tool_name("mcp:calc tool");
    let sse_tool_call = format!(
        "event: response.output_item.done\ndata: {{\"type\":\"response.output_item.done\",\"item\":{{\"type\":\"function_call\",\"call_id\":\"c1\",\"name\":\"{clean_name}\",\"arguments\":\"{{}}\"}}}}\n\nevent: response.completed\ndata: {{\"type\":\"response.completed\",\"response\":{{\"id\":\"resp_tc\",\"status\":\"completed\",\"output\":[]}}}}\n\n"
    );

    // 1. 非流式响应：改名声明工具自动还原为 "mcp:calc tool"
    fx.http.push(Reply::sse(&[&sse_tool_call]));
    let req_non_stream = serde_json::to_vec(&json!({
        "model": "gpt-5.4",
        "stream": false,
        "tools": [{"type": "function", "name": "mcp:calc tool", "parameters": {"type": "object"}}],
        "input": "calc"
    }))
    .expect("json");
    let r1 = fx
        .inference("codex", json!({}), "/v1/responses", &[], &req_non_stream)
        .await
        .expect("non-stream ok");
    let r1_json: serde_json::Value = serde_json::from_slice(&r1.body).expect("json");
    assert_eq!(r1_json["output"][0]["name"], "mcp:calc tool");

    // 2. 流式响应：存在改名工具时 SSE 事件同样还原回 "mcp:calc tool"
    fx.http.push(Reply::sse(&[&sse_tool_call]));
    let req_stream = serde_json::to_vec(&json!({
        "model": "gpt-5.4",
        "stream": true,
        "tools": [{"type": "function", "name": "mcp:calc tool", "parameters": {"type": "object"}}],
        "input": "calc"
    }))
    .expect("json");
    let r2 = fx
        .inference("codex", json!({}), "/v1/responses", &[], &req_stream)
        .await
        .expect("stream ok");
    let r2_text = String::from_utf8_lossy(&r2.body);
    assert!(r2_text.contains("\"name\":\"mcp:calc tool\""));
    assert!(!r2_text.contains(&clean_name));

    // 3. /v1/responses/compact 自动剥离跨厂商明文 reasoning 并规整长 call_id
    fx.http
        .push(Reply::json(200, &json!({"id": "cmp_1", "output": []})));
    let long_cid = format!("call_{}", "a".repeat(75));
    let req_compact = serde_json::to_vec(&json!({
        "model": "gpt-5.4",
        "input": [
            {"type": "reasoning", "content": [{"type": "reasoning_text", "text": "foreign"}]},
            {"type": "function_call", "call_id": long_cid, "name": "mcp:calc tool", "arguments": "{}"},
            {"type": "function_call_output", "call_id": long_cid, "output": "ok"}
        ]
    }))
    .expect("json");
    let r3 = fx
        .inference(
            "codex",
            json!({}),
            "/v1/responses/compact",
            &[],
            &req_compact,
        )
        .await
        .expect("compact ok");
    assert_eq!(r3.status, 200);

    // 4. /wham/usage 请求头不携带 version 头，且 401 Cloudflare 页不触发多余 token 刷新
    fx.http.push(Reply::raw(
        401,
        &[b"<html><title>Just a moment...</title></html>"],
    ));
    let cf401 = fx
        .provider("quota", json!({"provider-id": "codex", "cred": {}}))
        .await
        .expect_err("cf 401");
    assert!(cf401.message.contains("Cloudflare"));

    let sent = fx.http.sent();
    assert_eq!(
        sent.len(),
        4,
        "Cloudflare 401 不得发起多余 /oauth/token 刷新"
    );
    let compact_sent = sent[2].json();
    assert_eq!(compact_sent["input"].as_array().unwrap().len(), 2);
    assert_eq!(compact_sent["input"][0]["name"], clean_name);
    assert_eq!(sent[3].url, "https://chatgpt.com/backend-api/wham/usage");
    assert_eq!(sent[3].header("version"), None);
}

#[tokio::test]
async fn stage4_quota_credits_spend_limit_and_cloudflare_error() {
    let jwt = fake_jwt("acct-q-1", "q@example.com", "pro");
    let stored = json!({
        "auth_type": "oauth",
        "access_token": jwt,
        "refresh_token": "rt_q_1",
        "account_id": "acct-q-1"
    })
    .to_string();
    let fx = Fixture::new(&[("codex", stored.as_str())]);

    // 1. Pro 100% + Credits 可用 -> healthy=true，单位 credits
    fx.http.push(Reply::json(
        200,
        &json!({
            "plan_type": "pro",
            "rate_limit": {
                "allowed": false,
                "limit_reached": true,
                "primary_window": {
                    "used_percent": 100,
                    "limit_window_seconds": 604800,
                    "reset_after_seconds": 7200
                }
            },
            "credits": {
                "has_credits": true,
                "unlimited": false,
                "balance": "1500.5"
            }
        }),
    ));
    let q1 = fx
        .provider(
            "quota",
            json!({"provider-id": "codex", "cred": {}, "now-unix-secs": 1_700_000_000}),
        )
        .await
        .expect("quota pro credits");
    assert_eq!(q1["healthy"], true);
    assert_eq!(q1["unit"], "credits");
    assert_eq!(q1["display"], "1500.5 credits");
    assert!(q1["windows"][0]["resets_at"].is_string());

    // 2. Cloudflare 403 HTML 挑战页 -> 返回含 Cloudflare 诊断的友好中文错误，且不毒化 KeyPool
    fx.http.push(Reply::raw(
        403,
        &[b"<!DOCTYPE html><html><head><title>Just a moment...</title></head></html>"],
    ));
    let cf_err = fx
        .provider("quota", json!({"provider-id": "codex", "cred": {}}))
        .await
        .expect_err("cloudflare 403");
    assert!(
        cf_err.message.contains("Cloudflare"),
        "应明确提示 Cloudflare 拦截，收到：{}",
        cf_err.message
    );
}
