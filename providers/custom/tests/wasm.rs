//! `provider-custom` 真实 `wasmi` 端到端测试。

use serde_json::json;
use zenpie_host::bus::ErrorCode;
use zenpie_plugins_test_support::Reply;

zenpie_plugins_test_support::define_fixture!();

#[tokio::test]
async fn stage4_empty_config_has_no_providers_and_list_presets_has_no_builtins() {
    let empty = Fixture::with_settings(&[], json!({}));

    let listed = empty
        .provider("list-providers", json!({}))
        .await
        .expect("list-providers");
    assert_eq!(listed, json!([]));

    let presets = empty
        .call(
            "ui-decl",
            "invoke-action",
            json!({ "call": { "action": "list_presets", "inputs": {} } }),
        )
        .await
        .expect("list_presets");
    assert_eq!(presets["ok"], true);
    assert_eq!(presets["builtins"], json!([]));
    assert_eq!(presets["protocols"].as_array().map(Vec::len), Some(4));
    let preset_ids: Vec<&str> = presets["templates"]
        .as_array()
        .expect("templates")
        .iter()
        .filter_map(|t| t["id"].as_str())
        .collect();
    for expected in ["lmstudio", "llamacpp", "gpustack", "mlx-serve", "omlx"] {
        assert!(
            preset_ids.contains(&expected),
            "list_presets missing `{expected}`"
        );
    }

    let err = empty
        .call(
            "ui-decl",
            "invoke-action",
            json!({ "call": { "action": "test_connection", "inputs": {} } }),
        )
        .await
        .expect_err("0 instances should return friendly error");
    assert_eq!(err.code, ErrorCode::InvalidInput);
    assert!(err.message.contains("尚未配置"));
}

#[tokio::test]
async fn stage4_routes_all_four_protocols_v1_dedup_and_granted_hosts() {
    let settings = json!({
        "instances": {
            "chat-relay": {
                "label": "Chat 中转",
                "kind": "openai",
                "base_url": "https://relay.example.com/v1"
            },
            "resp-relay": {
                "label": "Responses 中转",
                "protocol": "openai_responses",
                "api_base": "https://relay.example.com/v1"
            },
            "claude-relay": {
                "label": "Claude 中转",
                "kind": "anthropic",
                "base_url": "https://relay.example.com/v1"
            },
            "gm-relay": {
                "label": "Gemini 中转",
                "kind": "gemini",
                "base_url": "https://gm.example.com"
            }
        }
    });
    let fx = Fixture::with_settings(
        &[
            ("chat-relay", "sk-chat-1"),
            ("resp-relay", "sk-resp-1"),
            ("claude-relay", "sk-ant-1"),
            ("gm-relay", "AIza-gm-1"),
        ],
        settings,
    );

    // 校验 list-providers 字段：包含 auth=["api_key","none"]、supports_custom_instances=true 且无 default_base_url
    let listed = fx
        .provider("list-providers", json!({}))
        .await
        .expect("list-providers");
    let arr = listed.as_array().expect("providers array");
    assert_eq!(arr.len(), 4);
    for item in arr {
        assert_eq!(item["auth"], json!(["api_key", "none"]));
        assert_eq!(item["supports_custom_instances"], true);
        assert!(
            item.get("default_base_url").is_none(),
            "custom instances must omit default_base_url"
        );
    }

    // 未授权主机必须被宿主 CapabilityDenied 拦截
    let denied = fx
        .inference(
            "chat-relay",
            json!({}),
            "/v1/chat/completions",
            &[],
            br#"{}"#,
        )
        .await
        .expect_err("ungranted host must be denied");
    assert_eq!(denied.code, ErrorCode::CapabilityDenied);

    // 运行期授权主机后放行
    fx.grant_hosts(&["relay.example.com", "gm.example.com"]);

    // 1. OpenAI Chat（校验 /v1 不重拼、Bearer 注入、客户端凭据剥离、UA 透传）
    fx.http.push(Reply::json(
        200,
        &json!({"choices": [{"message": {"content": "hi"}}]}),
    ));
    let chat = fx
        .inference(
            "chat-relay",
            json!({}),
            "/v1/chat/completions",
            &[
                ("authorization", "Bearer zpk_gateway_secret"),
                ("user-agent", "codex-cli/1.0"),
            ],
            br#"{"model":"gpt-5.2","messages":[]}"#,
        )
        .await
        .expect("chat");
    assert_eq!(chat.status, 200);

    // 2. OpenAI Responses
    fx.http.push(Reply::json(200, &json!({"id": "resp_1"})));
    let resp = fx
        .inference("resp-relay", json!({}), "/v1/responses", &[], br#"{}"#)
        .await
        .expect("responses");
    assert_eq!(resp.status, 200);

    // 3. Anthropic Messages
    fx.http.push(Reply::json(200, &json!({"id": "msg_1"})));
    let claude = fx
        .inference("claude-relay", json!({}), "/v1/messages", &[], br#"{}"#)
        .await
        .expect("messages");
    assert_eq!(claude.status, 200);

    // 4. Google Gemini Native
    fx.http.push(Reply::json(200, &json!({"candidates": []})));
    let gemini = fx
        .inference(
            "gm-relay",
            json!({}),
            "/v1beta/models/gemini-2.5-pro:generateContent",
            &[],
            br#"{}"#,
        )
        .await
        .expect("gemini native");
    assert_eq!(gemini.status, 200);

    let sent = fx.http.sent();
    assert_eq!(sent[0].url, "https://relay.example.com/v1/chat/completions");
    assert_eq!(sent[0].header("authorization"), Some("Bearer sk-chat-1"));
    assert_eq!(sent[0].header("user-agent"), Some("codex-cli/1.0"));

    assert_eq!(sent[1].url, "https://relay.example.com/v1/responses");
    assert_eq!(sent[1].header("authorization"), Some("Bearer sk-resp-1"));

    assert_eq!(sent[2].url, "https://relay.example.com/v1/messages");
    assert_eq!(sent[2].header("x-api-key"), Some("sk-ant-1"));
    assert_eq!(sent[2].header("anthropic-version"), Some("2023-06-01"));

    assert_eq!(
        sent[3].url,
        "https://gm.example.com/v1beta/models/gemini-2.5-pro:generateContent"
    );
    assert_eq!(sent[3].header("x-goog-api-key"), Some("AIza-gm-1"));

    // 5. Gemini 规范媒体转换（Imagen :predict）
    fx.http.push(Reply::json(
        200,
        &json!({
            "predictions": [{"bytesBase64Encoded": "iVBORw0KGgo=", "mimeType": "image/png"}]
        }),
    ));
    let img = fx
        .inference(
            "gm-relay",
            json!({}),
            "/v1/images/generations",
            &[],
            br#"{"model":"imagen-3.0-generate-002","prompt":"a red panda"}"#,
        )
        .await
        .expect("gemini image");
    assert_eq!(img.status, 200);
    let img_body: serde_json::Value = serde_json::from_slice(&img.body).expect("json body");
    assert_eq!(img_body["data"][0]["b64_json"], "iVBORw0KGgo=");
    assert_eq!(
        fx.http.sent()[4].url,
        "https://gm.example.com/v1beta/models/imagen-3.0-generate-002:predict"
    );
    assert_eq!(
        fx.http.sent()[4].header("x-goog-api-key"),
        Some("AIza-gm-1")
    );

    // 5b. Gemini Veo 百分号编码操作 ID 状态轮询与 /content 零拷贝视频流下载
    let op_encoded = "models%2Fveo-2.0-generate-001%2Foperations%2Fop-42";
    let video_uri = "https://gm.example.com/v1beta/files/vid42:download";
    fx.http.push(Reply::json(
        200,
        &json!({
            "name": "models/veo-2.0-generate-001/operations/op-42",
            "done": true,
            "response": {
                "generateVideoResponse": {
                    "generatedSamples": [{
                        "video": { "uri": video_uri }
                    }]
                }
            }
        }),
    ));
    let veo_status = fx
        .inference_with_method(
            "GET",
            "gm-relay",
            json!({}),
            &format!("/v1/videos/{op_encoded}"),
            &[],
            b"",
        )
        .await
        .expect("veo status");
    assert_eq!(veo_status.status, 200);
    let veo_status_json: serde_json::Value =
        serde_json::from_slice(&veo_status.body).expect("veo status json");
    assert_eq!(veo_status_json["status"], "completed");
    assert_eq!(veo_status_json["model"], "veo-2.0-generate-001");
    assert_eq!(
        fx.http.sent()[5].url,
        "https://gm.example.com/v1beta/models/veo-2.0-generate-001/operations/op-42"
    );
    assert_eq!(
        fx.http.sent()[5].header("x-goog-api-key"),
        Some("AIza-gm-1")
    );

    fx.http.push(Reply::json(
        200,
        &json!({
            "name": "models/veo-2.0-generate-001/operations/op-42",
            "done": true,
            "response": {
                "generateVideoResponse": {
                    "generatedSamples": [{
                        "video": { "uri": video_uri }
                    }]
                }
            }
        }),
    ));
    fx.http
        .push(Reply::raw(206, &[b"MP4-STREAM-CHUNK"]).with_header("content-type", "video/mp4"));
    let veo_content = fx
        .inference_with_method(
            "GET",
            "gm-relay",
            json!({}),
            &format!("/v1/videos/{op_encoded}/content"),
            &[("range", "bytes=0-15")],
            b"",
        )
        .await
        .expect("veo content");
    assert_eq!(veo_content.status, 206);
    assert_eq!(veo_content.body, b"MP4-STREAM-CHUNK");
    assert_eq!(
        fx.http.sent()[6].url,
        "https://gm.example.com/v1beta/models/veo-2.0-generate-001/operations/op-42"
    );
    assert_eq!(
        fx.http.sent()[7].url,
        "https://gm.example.com/v1beta/files/vid42:download?alt=media"
    );
    assert_eq!(fx.http.sent()[7].header("range"), Some("bytes=0-15"));
    assert_eq!(
        fx.http.sent()[7].header("x-goog-api-key"),
        Some("AIza-gm-1")
    );

    // 6. test_connection（显式指定 gm-relay，走 /v1beta/models）
    fx.http.push(Reply::json(
        200,
        &json!({
            "models": [{
                "name": "models/gemini-2.5-pro",
                "displayName": "Gemini 2.5 Pro",
                "supportedGenerationMethods": ["generateContent"]
            }]
        }),
    ));
    let tested = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({ "call": { "action": "test_connection", "inputs": { "provider_id": "gm-relay" } } }),
        )
        .await
        .expect("test_connection");
    assert_eq!(tested["ok"], true);
    assert_eq!(tested["provider_id"], "gm-relay");
    assert_eq!(tested["models_count"], 1);
    assert_eq!(
        fx.http.sent()[8].url,
        "https://gm.example.com/v1beta/models"
    );
}

#[tokio::test]
async fn stage4_keyless_lan_quick_form_auth_override_and_models_404() {
    // 顶层快捷表单直配 RFC1918 局域网免密服务
    let fx = Fixture::with_settings(
        &[],
        json!({
            "api_base": "http://192.168.1.50:8000/v1",
            "protocol": "openai",
            "label": "LAN vLLM"
        }),
    );
    fx.grant_hosts(&["192.168.1.50"]);

    fx.http.push(Reply::json(
        200,
        &json!({"choices": [{"message": {"content": "lan ok"}}]}),
    ));
    let resp = fx
        .inference(
            "custom",
            json!({}),
            "/v1/chat/completions",
            &[("authorization", "Bearer must-be-stripped")],
            br#"{"model":"qwen3-32b","messages":[]}"#,
        )
        .await
        .expect("lan chat");
    assert_eq!(resp.status, 200);
    let sent = fx.http.sent();
    assert_eq!(sent[0].url, "http://192.168.1.50:8000/v1/chat/completions");
    assert_eq!(sent[0].header("authorization"), None);

    // 上游 /v1/models 返回 404 时平滑返回空列表（test_connection 缺省取第一个实例 custom）
    fx.http
        .push(Reply::json(404, &json!({"error": "not found"})));
    let tested = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({ "call": { "action": "test_connection", "inputs": {} } }),
        )
        .await
        .expect("404 models ok");
    assert_eq!(tested["ok"], true);
    assert_eq!(tested["provider_id"], "custom");
    assert_eq!(tested["models_count"], 0);
    assert_eq!(fx.http.sent()[1].url, "http://192.168.1.50:8000/v1/models");

    // 显式 auth_mode = "bearer" 覆盖 Anthropic 端点鉴权头
    let override_fx = Fixture::with_settings(
        &[("custom", "sk-override-1")],
        json!({
            "api_base": "https://relay.example.com/v1",
            "protocol": "anthropic",
            "auth_mode": "bearer"
        }),
    );
    override_fx.grant_hosts(&["relay.example.com"]);
    override_fx
        .http
        .push(Reply::json(200, &json!({"id": "msg_ov"})));
    let ov_resp = override_fx
        .inference("custom", json!({}), "/v1/messages", &[], br#"{}"#)
        .await
        .expect("override bearer");
    assert_eq!(ov_resp.status, 200);
    let ov_sent = override_fx.http.sent();
    assert_eq!(
        ov_sent[0].header("authorization"),
        Some("Bearer sk-override-1")
    );
    assert_eq!(ov_sent[0].header("x-api-key"), None);
    assert_eq!(ov_sent[0].header("anthropic-version"), Some("2023-06-01"));

    // 显式授权后的回环地址可正常免密访问，未授权时拒绝；云元数据危险地址即使授权仍被宿主 SSRF 拦截
    let loopback = Fixture::with_settings(&[], json!({ "api_base": "http://127.0.0.1:8000/v1" }));
    let ungranted_lb = loopback
        .inference("custom", json!({}), "/v1/chat/completions", &[], br#"{}"#)
        .await
        .expect_err("ungranted loopback must be denied");
    assert_eq!(ungranted_lb.code, ErrorCode::CapabilityDenied);

    loopback.grant_hosts(&["127.0.0.1"]);
    loopback
        .http
        .push(Reply::json(200, &json!({"id": "chatcmpl-loopback"})));
    let lb_resp = loopback
        .inference("custom", json!({}), "/v1/chat/completions", &[], br#"{}"#)
        .await
        .expect("granted loopback should succeed");
    assert_eq!(lb_resp.status, 200);
    assert_eq!(
        loopback.http.sent()[0].url,
        "http://127.0.0.1:8000/v1/chat/completions"
    );
    let lb_ui = loopback
        .call("ui-decl", "describe", json!({}))
        .await
        .expect("describe loopback");
    assert_eq!(lb_ui["status"]["tone"], "ok");

    let metadata = Fixture::with_settings(&[], json!({ "api_base": "http://169.254.169.254/v1" }));
    metadata.grant_hosts(&["169.254.169.254"]);
    let meta_err = metadata
        .inference("custom", json!({}), "/v1/chat/completions", &[], br#"{}"#)
        .await
        .expect_err("cloud metadata address must be denied by host SSRF guard");
    assert_eq!(meta_err.code, ErrorCode::CapabilityDenied);
}

#[tokio::test]
async fn stage4_keypool_exhausted_and_invalid_propagate_errors_instead_of_keyless_fallback() {
    // 1. 402 quota-exhausted puts the sole configured key into cooldown -> next call MUST return
    //    ErrorCode::QuotaExhausted without leaking an unauthenticated HTTP request upstream!
    let exhausted = Fixture::with_settings(
        &[("custom", "sk-cooldown-1")],
        json!({ "api_base": "https://relay.example.com/v1" }),
    );
    exhausted.grant_hosts(&["relay.example.com"]);
    exhausted.http.push(Reply::json(
        402,
        &json!({ "error": { "code": "insufficient_quota", "message": "quota exceeded" } }),
    ));
    let first = exhausted
        .inference("custom", json!({}), "/v1/chat/completions", &[], br#"{}"#)
        .await
        .expect("first call returns upstream 402 and reports quota-exhausted");
    assert_eq!(first.status, 402);
    assert_eq!(exhausted.http.sent().len(), 1);

    let second_err = exhausted
        .inference("custom", json!({}), "/v1/chat/completions", &[], br#"{}"#)
        .await
        .expect_err("all keys in cooldown must return QuotaExhausted, not keyless fallback");
    assert_eq!(second_err.code, ErrorCode::QuotaExhausted);
    assert_eq!(
        exhausted.http.sent().len(),
        1,
        "must NOT send an unauthenticated request when pool is exhausted"
    );

    // 2. 401 unauthorized marks the sole configured key invalid -> next call MUST return
    //    ErrorCode::NeedsReauth without leaking an unauthenticated HTTP request upstream!
    let invalid = Fixture::with_settings(
        &[("custom", "sk-bad-1")],
        json!({ "api_base": "https://relay.example.com/v1" }),
    );
    invalid.grant_hosts(&["relay.example.com"]);
    invalid.http.push(Reply::json(
        401,
        &json!({ "error": { "message": "invalid api key" } }),
    ));
    let first_unauth = invalid
        .inference("custom", json!({}), "/v1/chat/completions", &[], br#"{}"#)
        .await
        .expect("first call returns upstream 401 and marks key invalid");
    assert_eq!(first_unauth.status, 401);
    assert_eq!(invalid.http.sent().len(), 1);

    let reauth_err = invalid
        .inference("custom", json!({}), "/v1/chat/completions", &[], br#"{}"#)
        .await
        .expect_err("all keys invalid must return NeedsReauth, not keyless fallback");
    assert_eq!(reauth_err.code, ErrorCode::NeedsReauth);
    assert_eq!(
        invalid.http.sent().len(),
        1,
        "must NOT send an unauthenticated request when all keys are invalid"
    );
}

#[tokio::test]
async fn stage4_litellm_and_new_api_templates_expose_and_route_gemini_native() {
    let fx = Fixture::with_settings(
        &[("litellm", "sk-litellm-1")],
        json!({
            "instances": {
                "litellm": {
                    "label": "LiteLLM Proxy",
                    "kind": "openai_responses",
                    "base_url": "http://192.168.1.50:4000/v1"
                }
            }
        }),
    );
    fx.grant_hosts(&["192.168.1.50"]);

    let listed = fx
        .provider("list-providers", json!({}))
        .await
        .expect("list-providers");
    assert_eq!(listed[0]["id"], "litellm");
    assert_eq!(
        listed[0]["protocols"],
        json!(["openai", "openai_responses", "anthropic", "gemini"])
    );

    fx.http.push(Reply::json(
        200,
        &json!({"data": [{"id": "gemini-2.5-pro"}]}),
    ));
    let catalog = fx
        .provider("models", json!({"provider-id": "litellm", "cred": {}}))
        .await
        .expect("models");
    assert_eq!(
        catalog[0]["protocols"],
        json!(["openai", "openai_responses", "anthropic", "gemini"])
    );

    fx.http
        .push(Reply::json(200, &json!({"candidates": [{"index": 0}]})));
    let gm = fx
        .inference(
            "litellm",
            json!({}),
            "/v1beta/models/gemini-2.5-pro:generateContent",
            &[("authorization", "Bearer zpk_gateway_must_strip")],
            br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#,
        )
        .await
        .expect("litellm gemini generateContent");
    assert_eq!(gm.status, 200);

    let sent = fx.http.sent();
    assert_eq!(sent[0].url, "http://192.168.1.50:4000/v1/models");
    assert_eq!(
        sent[1].url,
        "http://192.168.1.50:4000/v1beta/models/gemini-2.5-pro:generateContent"
    );
    assert_eq!(sent[1].header("x-goog-api-key"), Some("sk-litellm-1"));
    assert_eq!(sent[1].header("authorization"), None);
}
