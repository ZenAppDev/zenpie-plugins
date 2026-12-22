//! `tools-media-gen` 原生单元测试（覆盖生图同步/编辑/大图分流、生视频 20s 混合轮询、无状态恢复、429 退避与安全校验）。

use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};

use serde_json::{Value, json};
use zenpie_plugins_kit::header;

use crate::*;

struct FakeMediaIo {
    replies: RefCell<VecDeque<Result<Value, String>>>,
    calls: RefCell<Vec<(String, Value)>>,
    sleeps: RefCell<Vec<u64>>,
    store: RefCell<BTreeMap<String, Vec<u8>>>,
    clock_ms: RefCell<u64>,
}

impl FakeMediaIo {
    fn new(replies: Vec<Result<Value, String>>) -> Self {
        Self {
            replies: RefCell::new(replies.into()),
            calls: RefCell::new(Vec::new()),
            sleeps: RefCell::new(Vec::new()),
            store: RefCell::new(BTreeMap::new()),
            clock_ms: RefCell::new(0),
        }
    }
}

impl MediaIo for FakeMediaIo {
    fn invoke_provider(&self, provider_plugin_id: &str, payload: &Value) -> Result<Value, String> {
        self.calls
            .borrow_mut()
            .push((provider_plugin_id.to_string(), payload.clone()));
        self.replies
            .borrow_mut()
            .pop_front()
            .unwrap_or_else(|| Err("no mock provider reply".into()))
    }

    fn sleep_ms(&self, ms: u64) {
        self.sleeps.borrow_mut().push(ms);
        let mut c = self.clock_ms.borrow_mut();
        *c = c.saturating_add(ms);
    }

    fn storage_read(&self, key: &str) -> Option<Vec<u8>> {
        self.store.borrow().get(key).cloned()
    }

    fn storage_write(&self, key: &str, data: &[u8]) {
        self.store
            .borrow_mut()
            .insert(key.to_string(), data.to_vec());
    }

    fn storage_delete(&self, key: &str) {
        self.store.borrow_mut().remove(key);
    }

    fn now_ms(&self) -> Option<u64> {
        Some(*self.clock_ms.borrow())
    }
}

fn sample_ctx() -> Value {
    json!({
        "caller_key_id": "key-alpha",
        "base_url": "http://127.0.0.1:3625",
        "now_unix_secs": 1700000100,
        "available_media_models": [
            {
                "id": "openai/gpt-image-1",
                "provider_plugin_id": "provider-openai",
                "provider_id": "openai",
                "output_modalities": ["image"]
            },
            {
                "id": "volcengine/doubao-seedance-1-0-pro-250528",
                "provider_plugin_id": "provider-volcengine",
                "provider_id": "volcengine",
                "output_modalities": ["video"]
            }
        ]
    })
}

#[test]
fn discover_and_load_schema_dynamically_scope_media_models() {
    let ctx = sample_ctx();
    let settings = json!({"default_image_model": "openai/gpt-image-1"});
    let disc = discover_tools_response(&ctx, &settings);
    let tools = disc["tools"].as_array().expect("tools array");
    assert_eq!(tools.len(), 3);
    assert_eq!(tools[0]["name"], "generate_image");
    assert_eq!(
        tools[0]["input_schema"]["properties"]["model"]["enum"],
        json!(["openai/gpt-image-1"])
    );
    assert_eq!(tools[1]["name"], "generate_video");
    assert_eq!(
        tools[1]["input_schema"]["properties"]["model"]["enum"],
        json!(["volcengine/doubao-seedance-1-0-pro-250528"])
    );
    assert_eq!(tools[2]["name"], "generation_result");
    assert_eq!(tools[2]["annotations"]["readOnlyHint"], true);

    let ui = describe_ui(&settings);
    assert!(
        zenpie_decl::validate_config_schema(ui.config_schema.as_ref().expect("schema")).is_ok()
    );
}

#[test]
fn generate_image_sync_blobs_edits_and_ref_validation() {
    let io = FakeMediaIo::new(vec![Ok(json!({
        "status": 200,
        "headers": [],
        "body": {
            "model": "gpt-image-1",
            "data": [{
                "b64_json": "iVBORw0KGgo=",
                "mime_type": "image/png",
                "revised_prompt": "a bright cat"
            }]
        }
    }))]);

    let res = execute_generate_image(
        &io,
        &json!({
            "prompt": "draw a cat",
            "n": 1,
            "reference_images": ["https://cdn.example.com/ref.png", "data:image/png;base64,AAAA"]
        }),
        &sample_ctx(),
        &json!({"default_resolution": "2K"}),
    );
    assert_eq!(res["isError"], false);
    assert_eq!(
        res["_meta"][META_MEDIA_BLOBS][0]["data_b64"],
        json!("iVBORw0KGgo=")
    );
    assert_eq!(res["_meta"][META_MEDIA_BLOBS][0]["inline"], json!(true));
    assert_eq!(
        res["_meta"][META_TELEMETRY],
        json!({
            "provider_plugin_id": "provider-openai",
            "provider_id": "openai",
            "actual_model": "openai/gpt-image-1",
            "upstream_model": "gpt-image-1",
            "served_model": "gpt-image-1",
            "protocol": "images_edits",
            "upstream_status": 200,
            "stop_reason": "completed",
        })
    );

    let calls = io.calls.borrow();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, "provider-openai");
    assert_eq!(calls[0].1["req"]["url"], "/v1/images/edits");
    assert_eq!(calls[0].1["req"]["body"]["resolution"], "2K");
    assert_eq!(
        calls[0].1["req"]["body"]["images"].as_array().map(Vec::len),
        Some(2)
    );

    // Reject local paths and private IPs
    assert!(validate_media_ref("/etc/passwd").is_err());
    assert!(validate_media_ref("file:///tmp/a.png").is_err());
    assert!(validate_media_ref("https://127.0.0.1/a.png").is_err());
    assert!(validate_media_ref("data:text/html;base64,AAAA").is_err());
}

#[test]
fn generate_video_pending_at_20s_then_completed_via_generation_result() {
    let ctx = sample_ctx();
    let io = FakeMediaIo::new(vec![
        Ok(json!({"status": 200, "body": {"id": "cgt-2026-abc.v1", "status": "queued"}})),
        Ok(json!({"status": 200, "body": {"id": "cgt-2026-abc.v1", "status": "queued"}})),
        Ok(json!({"status": 200, "body": {"id": "cgt-2026-abc.v1", "status": "in_progress"}})),
        Ok(json!({"status": 200, "body": {"id": "cgt-2026-abc.v1", "status": "in_progress"}})),
        Ok(json!({"status": 200, "body": {"id": "cgt-2026-abc.v1", "status": "in_progress"}})),
        Ok(json!({
            "status": 200,
            "body": {
                "id": "cgt-2026-abc.v1",
                "status": "completed",
                "seconds": "5",
                "model": "doubao-seedance-1-0-pro-250528",
                "video_url": "https://ark-cdn.example.com/v.mp4"
            }
        })),
    ]);

    let pending = execute_generate_video(
        &io,
        &json!({"prompt": "ocean waves at sunset", "seconds": 5, "size": "16:9"}),
        &ctx,
        &json!({}),
    );
    assert_eq!(pending["isError"], false);
    assert_eq!(
        pending["_meta"][META_TELEMETRY],
        json!({
            "provider_plugin_id": "provider-volcengine",
            "provider_id": "volcengine",
            "actual_model": "volcengine/doubao-seedance-1-0-pro-250528",
            "upstream_model": "doubao-seedance-1-0-pro-250528",
            "served_model": "doubao-seedance-1-0-pro-250528",
            "protocol": "videos",
            "upstream_status": 200,
            "stop_reason": "pending",
        })
    );
    let vid_id = pending["_meta"][META_PENDING]
        .as_str()
        .expect("pending id")
        .to_string();
    assert!(vid_id.starts_with("vid_volcengine.cgt-2026-abc.v1.1700000100."));
    assert_eq!(io.sleeps.borrow().as_slice(), &[5_000, 5_000, 5_000]);

    let parsed = parse_video_job_id(&vid_id).expect("parse stateless id");
    assert!(parsed.is_video);
    assert_eq!(parsed.provider_id, "volcengine");
    assert_eq!(parsed.upstream_id, "cgt-2026-abc.v1");
    assert_eq!(parsed.started_unix_secs, 1700000100);

    // Different caller key is denied
    let mut other_ctx = ctx.clone();
    other_ctx["caller_key_id"] = json!("key-beta");
    let denied = execute_generation_result(&io, &json!({"id": vid_id}), &other_ctx);
    assert_eq!(denied["isError"], true);

    // Same caller polls and receives video_stream metadata
    let done = execute_generation_result(&io, &json!({"id": vid_id}), &ctx);
    assert_eq!(done["isError"], false);
    assert_eq!(
        done["_meta"][META_TELEMETRY],
        json!({
            "provider_plugin_id": "provider-volcengine",
            "provider_id": "volcengine",
            "actual_model": "volcengine/doubao-seedance-1-0-pro-250528",
            "upstream_model": "doubao-seedance-1-0-pro-250528",
            "served_model": "doubao-seedance-1-0-pro-250528",
            "protocol": "videos",
            "upstream_status": 200,
            "stop_reason": "completed",
        })
    );
    assert_eq!(done["_meta"][META_VIDEO_STREAM]["id"], json!(vid_id));
    assert_eq!(
        done["_meta"][META_VIDEO_STREAM]["provider_plugin_id"],
        json!("provider-volcengine")
    );
    assert_eq!(
        done["_meta"][META_VIDEO_STREAM]["pool"],
        json!("volcengine")
    );
    assert_eq!(
        done["_meta"][META_VIDEO_STREAM]["upstream_content_path"],
        json!("/v1/videos/cgt-2026-abc.v1/content")
    );
    assert!(
        done["content"][0]["text"]
            .as_str()
            .unwrap_or_default()
            .contains(&format!("http://127.0.0.1:3625/v1/videos/{vid_id}/content"))
    );
}

#[test]
fn video_poll_handles_429_retry_after_and_failed_status() {
    let ctx = sample_ctx();
    let io_429 = FakeMediaIo::new(vec![Ok(json!({
        "status": 429,
        "headers": [header("Retry-After", "30")],
        "body": {"error": {"message": "slow down"}}
    }))]);
    let id_429 = mint_job_id(&io_429, true, "volcengine", "task-429", 1700000100, &ctx);
    let res = execute_generation_result(&io_429, &json!({"id": id_429}), &ctx);
    assert_eq!(res["isError"], false);
    assert_eq!(res["_meta"][META_PENDING], json!(id_429));
    assert!(io_429.sleeps.borrow().is_empty());

    let io_fail = FakeMediaIo::new(vec![Ok(json!({
        "status": 200,
        "body": {"id": "task-bad", "status": "failed", "error": {"message": "safety filter"}}
    }))]);
    let id_bad = mint_job_id(&io_fail, true, "volcengine", "task-bad", 1700000100, &ctx);
    let failed = execute_generation_result(&io_fail, &json!({"id": id_bad}), &ctx);
    assert_eq!(failed["isError"], true);
    assert!(
        failed["content"][0]["text"]
            .as_str()
            .unwrap_or_default()
            .contains("safety filter")
    );
}

#[test]
fn resolves_zenmux_nano_banana_by_full_upstream_and_bare_name_and_extracts_multimodal_images() {
    let ctx = json!({
        "available_media_models": [
            {
                "id": "zenmux-builder/google/gemini-nano-banana-3",
                "provider_plugin_id": "provider-zenmux",
                "provider_id": "zenmux-builder",
                "pool": "zenmux-builder",
                "upstream_model": "google/gemini-nano-banana-3",
                "output_modalities": ["text", "image"]
            }
        ]
    });

    for wanted in [
        "zenmux-builder/google/gemini-nano-banana-3",
        "google/gemini-nano-banana-3",
        "gemini-nano-banana-3",
    ] {
        let io = FakeMediaIo::new(vec![Ok(json!({
            "status": 200,
            "headers": [],
            "body": {
                "candidates": [{
                    "content": {
                        "parts": [
                            {"text": "fresh nano banana"},
                            {"inlineData": {"mimeType": "image/png", "data": "iVBORw0KGgo="}}
                        ]
                    }
                }]
            }
        }))]);
        let res = execute_generate_image(
            &io,
            &json!({"prompt": "draw a banana", "model": wanted}),
            &ctx,
            &json!({}),
        );
        assert_eq!(res["isError"], false, "wanted={wanted}: {res}");
        assert_eq!(
            res["_meta"][META_MEDIA_BLOBS][0]["data_b64"],
            json!("iVBORw0KGgo=")
        );
        let calls = io.calls.borrow();
        assert_eq!(calls[0].0, "provider-zenmux");
        assert_eq!(calls[0].1["provider-id"], "zenmux-builder");
        assert_eq!(calls[0].1["cred"]["pool"], "zenmux-builder");
        assert_eq!(
            calls[0].1["req"]["body"]["model"],
            "google/gemini-nano-banana-3"
        );
    }

    // Also resolves via default_image_model setting ("google/gemini-nano-banana-3"),
    // and OpenAI multimodal chat responses WITH `id: "chatcmpl-..."` must NOT enter async polling!
    let io_def = FakeMediaIo::new(vec![Ok(json!({
        "status": 200,
        "headers": [],
        "body": {
            "id": "chatcmpl-nano-1",
            "choices": [{
                "message": {
                    "content": "banana done",
                    "images": [{"image_url": {"url": "data:image/jpeg;base64,/9j/4AAQ"}}]
                }
            }]
        }
    }))]);
    let res_def = execute_generate_image(
        &io_def,
        &json!({"prompt": "default banana"}),
        &ctx,
        &json!({"default_image_model": "google/gemini-nano-banana-3"}),
    );
    assert_eq!(res_def["isError"], false);
    assert!(res_def["_meta"].get(META_PENDING).is_none());
    assert_eq!(
        res_def["_meta"][META_MEDIA_BLOBS][0]["data_b64"],
        json!("/9j/4AAQ")
    );
    assert_eq!(io_def.calls.borrow().len(), 1);

    // When a non-ZenMux provider rejects /v1/images/generations, multimodal Gemini Nano Banana
    // falls back to :generateContent and then /v1/chat/completions (modalities: ["text", "image"]).
    let or_ctx = json!({
        "available_media_models": [
            {
                "id": "openrouter/google/gemini-nano-banana-3",
                "provider_plugin_id": "provider-openrouter",
                "provider_id": "openrouter",
                "pool": "openrouter",
                "upstream_model": "google/gemini-nano-banana-3",
                "output_modalities": ["text", "image"]
            }
        ]
    });
    let io_fb = FakeMediaIo::new(vec![
        Err("[invalid-input] provider-openrouter 不支持推理路径 `/v1/images/generations`".into()),
        Err("[invalid-input] provider-openrouter 不支持推理路径 `/v1beta/models/google/gemini-nano-banana-3:generateContent`".into()),
        Ok(json!({
            "status": 200,
            "headers": [],
            "body": {
                "id": "chatcmpl-or-9",
                "choices": [{
                    "message": {
                        "content": "rendered via chat",
                        "images": [{"image_url": {"url": "data:image/png;base64,iVBORw0KGgo="}}]
                    }
                }]
            }
        })),
    ]);
    let res_fb = execute_generate_image(
        &io_fb,
        &json!({"prompt": "banana on openrouter", "model": "google/gemini-nano-banana-3"}),
        &or_ctx,
        &json!({}),
    );
    assert_eq!(res_fb["isError"], false, "fallback failed: {res_fb}");
    assert_eq!(
        res_fb["_meta"][META_MEDIA_BLOBS][0]["data_b64"],
        json!("iVBORw0KGgo=")
    );
    let fb_calls = io_fb.calls.borrow();
    assert_eq!(fb_calls.len(), 3);
    assert_eq!(fb_calls[0].1["req"]["url"], "/v1/images/generations");
    assert_eq!(
        fb_calls[1].1["req"]["url"],
        "/v1beta/models/google/gemini-nano-banana-3:generateContent"
    );
    assert_eq!(fb_calls[2].1["req"]["url"], "/v1/chat/completions");
    assert_eq!(
        fb_calls[2].1["req"]["body"]["modalities"],
        json!(["text", "image"])
    );
    assert_eq!(
        res_fb["_meta"][META_TELEMETRY],
        json!({
            "provider_plugin_id": "provider-openrouter",
            "provider_id": "openrouter",
            "actual_model": "openrouter/google/gemini-nano-banana-3",
            "upstream_model": "google/gemini-nano-banana-3",
            "served_model": "google/gemini-nano-banana-3",
            "protocol": "openai_chat",
            "upstream_status": 200,
            "stop_reason": "completed",
        })
    );
}

#[test]
fn telemetry_captures_gemini_and_openai_chat_fallback_usage_and_upstream_errors() {
    let ctx = json!({
        "available_media_models": [
            {
                "id": "zenmux-builder/google/gemini-nano-banana-3",
                "provider_plugin_id": "provider-zenmux",
                "provider_id": "zenmux-builder",
                "pool": "zenmux-builder",
                "upstream_model": "google/gemini-nano-banana-3",
                "output_modalities": ["text", "image"]
            }
        ]
    });

    // 1. Gemini :generateContent fallback extracts modelVersion, finishReason, and usageMetadata
    let io_gemini = FakeMediaIo::new(vec![
        Ok(json!({"status": 404, "headers": [], "body": {"error": {"message": "not found"}}})),
        Ok(json!({
            "status": 200,
            "headers": [],
            "body": {
                "modelVersion": "gemini-nano-banana-3-001",
                "candidates": [{
                    "finishReason": "STOP",
                    "content": {
                        "parts": [
                            {"inlineData": {"mimeType": "image/png", "data": "iVBORw0KGgo="}}
                        ]
                    }
                }],
                "usageMetadata": {
                    "promptTokenCount": 42,
                    "candidatesTokenCount": 1200,
                    "thoughtsTokenCount": 80
                }
            }
        })),
    ]);
    let res_g = execute_generate_image(
        &io_gemini,
        &json!({"prompt": "neon skyline"}),
        &ctx,
        &json!({}),
    );
    assert_eq!(res_g["isError"], false);
    assert_eq!(
        res_g["_meta"][META_TELEMETRY],
        json!({
            "provider_plugin_id": "provider-zenmux",
            "provider_id": "zenmux-builder",
            "actual_model": "zenmux-builder/google/gemini-nano-banana-3",
            "upstream_model": "google/gemini-nano-banana-3",
            "served_model": "gemini-nano-banana-3-001",
            "protocol": "gemini",
            "upstream_status": 200,
            "stop_reason": "STOP",
            "input_tokens": 42,
            "output_tokens": 1280,
        })
    );

    // 2. OpenAI /v1/chat/completions fallback extracts model, finish_reason, and usage tokens
    let io_chat = FakeMediaIo::new(vec![
        Ok(json!({"status": 404, "headers": [], "body": {}})),
        Ok(json!({"status": 405, "headers": [], "body": {}})),
        Ok(json!({
            "status": 200,
            "headers": [],
            "body": {
                "id": "chatcmpl-2",
                "model": "google/gemini-nano-banana-3-live",
                "choices": [{
                    "finish_reason": "stop",
                    "message": {
                        "images": [{"image_url": {"url": "data:image/png;base64,iVBORw0KGgo="}}]
                    }
                }],
                "usage": {
                    "prompt_tokens": 18,
                    "completion_tokens": 512
                }
            }
        })),
    ]);
    let res_c = execute_generate_image(
        &io_chat,
        &json!({"prompt": "watercolor forest"}),
        &ctx,
        &json!({}),
    );
    assert_eq!(res_c["isError"], false);
    assert_eq!(
        res_c["_meta"][META_TELEMETRY],
        json!({
            "provider_plugin_id": "provider-zenmux",
            "provider_id": "zenmux-builder",
            "actual_model": "zenmux-builder/google/gemini-nano-banana-3",
            "upstream_model": "google/gemini-nano-banana-3",
            "served_model": "google/gemini-nano-banana-3-live",
            "protocol": "openai_chat",
            "upstream_status": 200,
            "stop_reason": "stop",
            "input_tokens": 18,
            "output_tokens": 512,
        })
    );

    // 3. Post-resolve upstream HTTP error preserves telemetry with stop_reason = "error"
    let io_http_err = FakeMediaIo::new(vec![Ok(json!({
        "status": 502,
        "headers": [],
        "body": {"error": {"message": "upstream overloaded"}}
    }))]);
    let res_err = execute_generate_image(
        &io_http_err,
        &json!({"prompt": "stormy sea"}),
        &ctx,
        &json!({}),
    );
    assert_eq!(res_err["isError"], true);
    assert_eq!(
        res_err["_meta"][META_TELEMETRY],
        json!({
            "provider_plugin_id": "provider-zenmux",
            "provider_id": "zenmux-builder",
            "actual_model": "zenmux-builder/google/gemini-nano-banana-3",
            "upstream_model": "google/gemini-nano-banana-3",
            "served_model": "google/gemini-nano-banana-3",
            "protocol": "images_generations",
            "upstream_status": 502,
            "stop_reason": "error",
        })
    );

    // 4. Post-resolve provider invoke failure attaches telemetry without upstream_status
    let io_transport_err = FakeMediaIo::new(vec![Err("connection reset".into())]);
    let res_t = execute_generate_image(
        &io_transport_err,
        &json!({"prompt": "mountain dawn"}),
        &sample_ctx(),
        &json!({}),
    );
    assert_eq!(res_t["isError"], true);
    assert_eq!(
        res_t["_meta"][META_TELEMETRY],
        json!({
            "provider_plugin_id": "provider-openai",
            "provider_id": "openai",
            "actual_model": "openai/gpt-image-1",
            "upstream_model": "gpt-image-1",
            "served_model": "gpt-image-1",
            "protocol": "images_generations",
            "stop_reason": "error",
        })
    );

    // 5. Pre-resolve validation errors do NOT fabricate telemetry
    let pre_err = execute_generate_image(
        &FakeMediaIo::new(vec![]),
        &json!({"prompt": "   "}),
        &ctx,
        &json!({}),
    );
    assert_eq!(pre_err["isError"], true);
    assert!(pre_err.get("_meta").is_none());
}
