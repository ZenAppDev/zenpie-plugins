//! `tools-model-catalog` 纯函数单元测试：流式零 DOM 解析、TTL/ETag 刷新、厂商映射、
//! 全家桶离线推理档位矩阵与能力分类标签校验。

mod family_heuristics;
mod names;
mod pricing;

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::Read;

use serde_json::{Value, json};
use zenpie_plugin::PluginError;

use crate::catalog::{
    CatalogIo, HttpStreamOutcome, catalog_status, refresh_catalog, save_catalog_snapshot,
};
use crate::enrich::enrich_catalog;
use crate::keys::is_catalog_aggregator;
use crate::matrix::{OfflineReasoningProfile, offline_reasoning_profile};
use crate::parser::{
    ModelLimit, ModelModalities, ModelPricing, ModelsDevReasoning, parse_models_dev_reader,
    parse_models_dev_slice,
};
use crate::{backend_info_json, describe_ui, discover_tools_response};

struct TinyChunkReader<'a> {
    bytes: &'a [u8],
    pos: usize,
    chunk_size: usize,
}

impl<'a> Read for TinyChunkReader<'a> {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if self.pos >= self.bytes.len() || out.is_empty() {
            return Ok(0);
        }
        let n = out
            .len()
            .min(self.chunk_size)
            .min(self.bytes.len() - self.pos);
        out[..n].copy_from_slice(&self.bytes[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

struct MemoryIo {
    storage: RefCell<BTreeMap<String, Vec<u8>>>,
    next_http: RefCell<Option<Result<HttpStreamOutcome, PluginError>>>,
    seen_etags: RefCell<Vec<Option<String>>>,
}

impl Default for MemoryIo {
    fn default() -> Self {
        Self {
            storage: RefCell::new(BTreeMap::new()),
            next_http: RefCell::new(None),
            seen_etags: RefCell::new(Vec::new()),
        }
    }
}

impl MemoryIo {
    fn set_http(&self, res: Result<HttpStreamOutcome, PluginError>) {
        *self.next_http.borrow_mut() = Some(res);
    }
}

impl CatalogIo for MemoryIo {
    fn fetch_models_dev_stream(
        &self,
        etag: Option<&str>,
        _timeout_ms: u32,
    ) -> Result<HttpStreamOutcome, PluginError> {
        self.seen_etags.borrow_mut().push(etag.map(str::to_string));
        self.next_http
            .borrow_mut()
            .take()
            .unwrap_or_else(|| Err(PluginError::internal("no mock response")))
    }

    fn storage_read(&self, key: &str) -> Option<Vec<u8>> {
        self.storage.borrow().get(key).cloned()
    }

    fn storage_write(&self, key: &str, data: &[u8]) -> Result<(), PluginError> {
        self.storage
            .borrow_mut()
            .insert(key.to_string(), data.to_vec());
        Ok(())
    }
}

#[test]
fn info_and_discover_tools_contract() {
    let info = backend_info_json();
    assert_eq!(info["capability"], "model-catalog");
    assert_eq!(info["source"], "models.dev");
    assert_eq!(discover_tools_response(), json!({"tools": []}));
}

#[test]
fn streams_models_dev_via_tiny_chunks_extracting_limits_modalities_cost_and_release_date() {
    let raw = br#"{
        "openai": {
            "name": "OpenAI",
            "npm": "@ai-sdk/openai",
            "extra_nested": {"a": [1, 2, 3]},
            "models": {
                "gpt-5.4": {
                    "id": "gpt-5.4",
                    "name": "GPT-5.4",
                    "cost": {"input": 5.0, "output": 15.0, "cache_read": 1.25},
                    "limit": {"context": 200000, "output": 999999, "extra": true},
                    "modalities": {"input": ["Text", "Image"], "output": ["Text"]},
                    "release_date": "2025-11-10",
                    "tool_call": true,
                    "attachment": true,
                    "reasoning": true,
                    "reasoning_options": [
                        {"type": "effort", "values": ["low", 123, "high", "xhigh"]},
                        {"type": "unknown", "values": null}
                    ]
                },
                "bad-types": {
                    "id": 42,
                    "limit": {"context": "invalid", "output": 4096},
                    "reasoning": "yes",
                    "reasoning_options": "not-an-array"
                }
            }
        },
        "anthropic": {
            "models": {
                "claude-sonnet-4": {
                    "id": "claude-sonnet-4-alias",
                    "limit": {"context": 200000, "output": 64000},
                    "reasoning": true,
                    "reasoning_options": [{"type": "budget"}, {"type": "toggle"}]
                },
                "claude-instant": {
                    "reasoning": false
                }
            }
        },
        "malformed_provider": "ignored"
    }"#;

    let reader = TinyChunkReader {
        bytes: raw,
        pos: 0,
        chunk_size: 13,
    };
    let parsed = parse_models_dev_reader(reader).expect("stream parse");
    let gpt = &parsed.providers["openai"]["gpt-5.4"];
    assert_eq!(
        gpt.reasoning,
        Some(ModelsDevReasoning::Effort {
            values: vec!["low".into(), "high".into(), "xhigh".into()]
        })
    );
    assert_eq!(
        gpt.limit,
        Some(ModelLimit {
            context: Some(200_000),
            output: Some(200_000),
        })
    );
    assert_eq!(
        gpt.modalities,
        Some(ModelModalities {
            input: vec!["text".into(), "image".into()],
            output: vec!["text".into()],
        })
    );
    assert_eq!(
        gpt.pricing,
        Some(ModelPricing {
            input: Some(5.0),
            output: Some(15.0),
            cache_read: Some(1.25),
            cache_write: None,
            cache_write_1h: None,
            reasoning: None,
            over_200k: None,
            over_272k: None,
            currency: None,
            source: None,
        })
    );
    assert_eq!(gpt.release_date.as_deref(), Some("2025-11-10"));
    assert_eq!(gpt.tool_call, Some(true));
    assert_eq!(gpt.attachment, Some(true));

    assert_eq!(
        parsed.providers["openai"]["bad-types"].limit,
        Some(ModelLimit {
            context: None,
            output: Some(4096),
        })
    );
    assert!(parsed.providers["openai"]["bad-types"].reasoning.is_none());
    assert_eq!(
        parsed.providers["anthropic"]["claude-sonnet-4"].reasoning,
        Some(ModelsDevReasoning::BudgetOnly { toggle: true })
    );
    assert_eq!(
        parsed.providers["anthropic"]["claude-sonnet-4-alias"].reasoning,
        Some(ModelsDevReasoning::BudgetOnly { toggle: true })
    );
    assert_eq!(
        parsed.providers["anthropic"]["claude-instant"].reasoning,
        Some(ModelsDevReasoning::Disabled)
    );

    // 紧凑持久化往返一致
    let encoded = parsed.encode_storage_bytes();
    let decoded = crate::parser::ParsedCatalog::decode_storage_bytes(&encoded).expect("decode");
    assert_eq!(decoded.providers["openai"]["gpt-5.4"], *gpt);
}

#[test]
fn refresh_supports_ttl_force_debounce_304_and_preserves_cache_on_error() {
    let io = MemoryIo::default();
    let settings = json!({"ttl_secs": 3600});

    let empty_status = catalog_status(&io, &json!({"now_unix_secs": 1000}), &settings);
    assert_eq!(empty_status["source_status"], "empty");
    assert_eq!(empty_status["populated"], false);

    let catalog = parse_models_dev_slice(
        br#"{"openai":{"models":{"gpt-5.4":{"id":"gpt-5.4","reasoning":true,"reasoning_options":[{"type":"effort","values":["low","high"]}]}}}}"#,
    )
    .expect("parse");
    io.set_http(Ok(HttpStreamOutcome::Catalog {
        etag: Some("\"v1\"".into()),
        date_secs: None,
        catalog,
    }));

    let r1 = refresh_catalog(
        &io,
        &json!({"force": false, "now_unix_secs": 1000}),
        &settings,
    )
    .expect("first refresh");
    assert_eq!(r1["refreshed"], true);
    assert_eq!(r1["skipped"], false);
    assert_eq!(r1["provider_count"], 1);
    assert_eq!(r1["model_count"], 1);
    assert_eq!(r1["etag"], "\"v1\"");

    // TTL 内 force=false 跳过网络请求
    let r2 = refresh_catalog(
        &io,
        &json!({"force": false, "now_unix_secs": 1500}),
        &settings,
    )
    .expect("ttl skip");
    assert_eq!(r2["refreshed"], false);
    assert_eq!(r2["skipped"], true);

    // 5 分钟防抖内 force=true 也跳过
    let r3 = refresh_catalog(
        &io,
        &json!({"force": true, "now_unix_secs": 1100}),
        &settings,
    )
    .expect("debounce skip");
    assert_eq!(r3["skipped"], true);

    // 超过 5 分钟后 force=true 发送 If-None-Match 并处理 304
    io.set_http(Ok(HttpStreamOutcome::NotModified {
        etag: Some("\"v2\"".into()),
        date_secs: None,
    }));
    let r4 = refresh_catalog(
        &io,
        &json!({"force": true, "now_unix_secs": 1400}),
        &settings,
    )
    .expect("304 refresh");
    assert_eq!(r4["refreshed"], false);
    assert_eq!(r4["skipped"], false);
    assert_eq!(r4["not_modified"], true);
    assert_eq!(r4["fetched_at"], 1400);
    assert_eq!(r4["etag"], "\"v2\"");
    assert_eq!(
        io.seen_etags.borrow().last().and_then(|o| o.as_deref()),
        Some("\"v1\"")
    );

    // 上游失败时返回 Err 但保留已缓存索引且更新 last_error
    io.set_http(Err(PluginError::internal("timeout")));
    assert!(
        refresh_catalog(
            &io,
            &json!({"force": true, "now_unix_secs": 6000}),
            &settings
        )
        .is_err()
    );
    let st = catalog_status(&io, &json!({"now_unix_secs": 6000}), &settings);
    assert_eq!(st["populated"], true);
    assert_eq!(st["source_status"], "stale");
    assert_eq!(st["last_error"], "timeout");

    let desc = describe_ui(&settings, &crate::load_meta(&io));
    assert!(desc.status.is_some());
}

#[test]
fn enrich_covers_vendor_mapping_kin_inheritance_offline_matrix_and_capability_flags() {
    let io = MemoryIo::default();
    let catalog_json = json!({
        "anthropic": {
            "models": {
                "claude-opus-4-7": {
                    "id": "claude-opus-4-7",
                    "reasoning": true,
                    "limit": {"context": 1000000, "output": 128000},
                    "modalities": {"input": ["text", "image"], "output": ["text"]},
                    "cost": {"input": 15.0, "output": 75.0},
                    "release_date": "2026-01-15",
                    "reasoning_options": [
                        {"type": "toggle"},
                        {"type": "effort", "values": ["low", "medium", "high", "xhigh", "max"]}
                    ]
                },
                "claude-3-5-sonnet": {
                    "id": "claude-3-5-sonnet",
                    "reasoning": false
                }
            }
        },
        "openai": {
            "models": {
                "gpt-5.4": {
                    "id": "gpt-5.4",
                    "reasoning": true,
                    "limit": {"context": 200000, "output": 100000},
                    "modalities": {"input": ["text", "image"], "output": ["text"]},
                    "reasoning_options": [
                        {"type": "effort", "values": ["none", "low", "medium", "high", "xhigh"]}
                    ]
                },
                "gpt-5.1-codex": {
                    "id": "gpt-5.1-codex",
                    "reasoning": true,
                    "reasoning_options": [
                        {"type": "effort", "values": ["low", "medium", "high"]}
                    ]
                },
                "gpt-6.2-sol": {
                    "id": "gpt-6.2-sol",
                    "reasoning": true,
                    "reasoning_options": [
                        {"type": "effort", "values": ["low", "medium", "high", "xhigh", "max"]}
                    ]
                },
                "gpt-4o": {
                    "id": "gpt-4o",
                    "reasoning": false
                }
            }
        },
        "google": {
            "models": {
                "gemini-4-neon": {
                    "id": "gemini-4-neon",
                    "reasoning": true,
                    "reasoning_options": [
                        {"type": "effort", "values": ["low", "medium", "high", "xhigh"]}
                    ]
                },
                "gemini-2.5-flash": {
                    "id": "gemini-2.5-flash",
                    "reasoning": true,
                    "reasoning_options": [
                        {"type": "toggle"},
                        {"type": "budget", "min": 0, "max": 24576}
                    ]
                }
            }
        },
        "deepseek": {
            "models": {
                "deepseek-r1": {
                    "id": "deepseek-r1",
                    "reasoning": true
                }
            }
        },
        "meta": {
            "models": {
                "muse-ember-1.1": {
                    "id": "muse-ember-1.1",
                    "reasoning": true,
                    "limit": {"context": 262144, "output": 524288},
                    "reasoning_options": [
                        {"type": "effort", "values": ["minimal", "low", "medium", "high", "xhigh", "max"]}
                    ]
                }
            }
        },
        "zenmux": {
            "models": {
                "anthropic/claude-opus-4.7": {
                    "id": "anthropic/claude-opus-4.7",
                    "reasoning": true,
                    "reasoning_options": [
                        {"type": "effort", "values": ["low", "medium", "high"]}
                    ]
                },
                "custom-vendor/zenmux-only-think": {
                    "id": "custom-vendor/zenmux-only-think",
                    "reasoning": true,
                    "reasoning_options": [
                        {"type": "effort", "values": ["low", "high", "max"]}
                    ]
                }
            }
        },
        "openrouter": {
            "models": {
                "futurevendor/future-brand-model-2.0": {
                    "id": "futurevendor/future-brand-model-2.0",
                    "reasoning": true,
                    "reasoning_options": [
                        {"type": "effort", "values": ["low", "medium", "high", "max"]}
                    ]
                },
                "vendor-a/shared-model-x": {
                    "id": "vendor-a/shared-model-x",
                    "reasoning": true,
                    "reasoning_options": [{"type": "effort", "values": ["low", "high"]}]
                },
                "vendor-b/shared-model-x": {
                    "id": "vendor-b/shared-model-x",
                    "reasoning": true,
                    "reasoning_options": [
                        {"type": "effort", "values": ["minimal", "low", "medium", "high", "xhigh", "max"]}
                    ]
                }
            }
        }
    });
    let parsed =
        parse_models_dev_slice(&serde_json::to_vec(&catalog_json).unwrap()).expect("parse");
    save_catalog_snapshot(&io, &parsed, 1_000, None).expect("save");

    let res = enrich_catalog(
        &io,
        &json!({
            "requests": [
                {
                    "plugin_id": "provider-zenmux",
                    "provider_id": "zenmux-builder",
                    "default_protocols": ["openai"],
                    "models": [
                        {
                            "id": "anthropic/claude-opus-4.7",
                            "capabilities": {"reasoning": true},
                            "reasoning_efforts": ["low", "medium", "high"]
                        },
                        {
                            "id": "openai/gpt-5.1-codex",
                            "capabilities": {"reasoning": false}
                        },
                        {
                            "id": "openai/gpt-6.3-sol"
                        },
                        {
                            "id": "deepseek/deepseek-r1",
                            "capabilities": {"reasoning": true},
                            "reasoning_efforts": ["low", "medium", "high"]
                        },
                        {
                            "id": "custom-vendor/zenmux-only-think"
                        },
                        {
                            "id": "meta/muse-ember-1.1"
                        },
                        {
                            "id": "google/imagen-3",
                            "protocols": ["images"],
                            "supported_apis": ["images"],
                            "capabilities": {"output_modalities": ["image"]}
                        },
                        {
                            "id": "claude-3-5-sonnet-20241022",
                            "capabilities": {"reasoning": false}
                        }
                    ]
                },
                {
                    "plugin_id": "provider-custom",
                    "provider_id": "my-custom-gateway",
                    "is_aggregator": true,
                    "default_protocols": ["openai"],
                    "models": [
                        {"id": "[vip]gpt-5.4"},
                        {"id": "bedrock/us.anthropic.claude-opus-4-7-v1:0"},
                        {"id": "future-brand-model-2.0"},
                        {"id": "vendor-a/shared-model-x"},
                        {"id": "gpt-3-legacy"},
                        {
                            "id": "my-private-think",
                            "capabilities": {"reasoning": true},
                            "reasoning_efforts": ["medium", "xhigh"]
                        },
                        {
                            "id": "text-embedding-3-large",
                            "protocols": ["openai"],
                            "supported_apis": ["/v1/embeddings"],
                            "capabilities": {"reasoning": true},
                            "reasoning_efforts": ["low", "high"]
                        }
                    ]
                },
                {
                    "plugin_id": "provider-custom",
                    "provider_id": "my-custom-relay",
                    "default_protocols": ["openai_chat"],
                    "models": [
                        {"id": "[vip]gpt-5.4"},
                        {
                            "id": "bedrock/us.anthropic.claude-opus-4-7-v1:0",
                            "capabilities": {"reasoning": false}
                        },
                        {"id": "future-brand-model-2.0"}
                    ]
                }
            ]
        }),
    )
    .expect("enrich ok");

    let zm = res["results"][0]["models"].as_array().expect("zm");
    let by_id = |arr: &[Value], id: &str| -> Value {
        arr.iter().find(|m| m["id"] == id).cloned().expect(id)
    };

    let opus = by_id(zm, "anthropic/claude-opus-4.7");
    assert_eq!(
        opus["reasoning_efforts"],
        json!(["low", "medium", "high", "xhigh", "max"])
    );
    assert_eq!(
        opus["limit"],
        json!({"context": 1_000_000, "output": 128_000})
    );
    assert_eq!(
        opus["pricing"],
        json!({"input": 15.0, "output": 75.0, "source": "catalog"})
    );
    assert_eq!(opus["release_date"], "2026-01-15");
    assert_eq!(opus["supports_vision"], true);
    assert_eq!(opus["supports_reasoning"], true);
    assert_eq!(opus["recommended"], true);
    assert_eq!(opus["dated_snapshot"], false);

    let codex = by_id(zm, "openai/gpt-5.1-codex");
    assert_eq!(codex["capabilities"]["reasoning"], true);
    assert_eq!(codex["reasoning_efforts"], json!(["low", "medium", "high"]));

    let sol = by_id(zm, "openai/gpt-6.3-sol");
    assert_eq!(
        sol["reasoning_efforts"],
        json!(["low", "medium", "high", "xhigh", "max"])
    );

    let r1 = by_id(zm, "deepseek/deepseek-r1");
    assert_eq!(r1["reasoning_efforts"], json!([]));
    assert_eq!(r1["supports_reasoning"], true);

    let zm_only = by_id(zm, "custom-vendor/zenmux-only-think");
    assert_eq!(zm_only["reasoning_efforts"], json!(["low", "high", "max"]));

    let muse = by_id(zm, "meta/muse-ember-1.1");
    assert_eq!(
        muse["limit"],
        json!({"context": 262_144, "output": 262_144})
    );

    let imagen = by_id(zm, "google/imagen-3");
    assert_eq!(imagen["supports_image_gen"], true);
    assert_eq!(imagen["supports_vision"], false);
    assert_eq!(imagen["recommended"], false);

    let snap = by_id(zm, "claude-3-5-sonnet-20241022");
    assert_eq!(snap["dated_snapshot"], true);
    assert_eq!(snap["recommended"], false);

    let gw = res["results"][1]["models"].as_array().expect("gw");
    assert_eq!(
        by_id(gw, "[vip]gpt-5.4")["reasoning_efforts"],
        json!(["none", "low", "medium", "high", "xhigh"])
    );
    assert_eq!(
        by_id(gw, "bedrock/us.anthropic.claude-opus-4-7-v1:0")["reasoning_efforts"],
        json!(["low", "medium", "high", "xhigh", "max"])
    );
    assert_eq!(
        by_id(gw, "future-brand-model-2.0")["reasoning_efforts"],
        json!(["low", "medium", "high", "max"])
    );
    assert_eq!(
        by_id(gw, "vendor-a/shared-model-x")["reasoning_efforts"],
        json!(["low", "high"])
    );
    assert_eq!(by_id(gw, "gpt-3-legacy")["reasoning_efforts"], json!([]));
    assert_eq!(
        by_id(gw, "my-private-think")["reasoning_efforts"],
        json!(["medium", "xhigh"])
    );
    let embed = by_id(gw, "text-embedding-3-large");
    assert_eq!(embed["reasoning_efforts"], json!([]));
    assert_eq!(embed["supports_reasoning"], false);
    assert_eq!(embed["recommended"], false);

    let custom = res["results"][2]["models"].as_array().expect("custom");
    assert_eq!(
        by_id(custom, "[vip]gpt-5.4")["reasoning_efforts"],
        json!(["none", "low", "medium", "high", "xhigh"])
    );
    let custom_opus = by_id(custom, "bedrock/us.anthropic.claude-opus-4-7-v1:0");
    assert_eq!(custom_opus["capabilities"]["reasoning"], true);
    assert_eq!(
        custom_opus["reasoning_efforts"],
        json!(["low", "medium", "high", "xhigh", "max"])
    );
    assert_eq!(
        by_id(custom, "future-brand-model-2.0")["reasoning_efforts"],
        json!(["low", "medium", "high", "max"])
    );
}

#[test]
fn is_catalog_aggregator_supports_provider_custom_without_single_vendor() {
    assert!(is_catalog_aggregator("provider-custom", "my-relay"));
    assert!(is_catalog_aggregator("provider-custom", "custom"));
    assert!(is_catalog_aggregator("PROVIDER-CUSTOM", "custom"));
    assert!(is_catalog_aggregator("provider-openrouter", "openrouter"));

    assert!(!is_catalog_aggregator("provider-openai", "openai"));
    assert!(!is_catalog_aggregator("provider-anthropic", "anthropic"));
    assert!(!is_catalog_aggregator("provider-gemini", "gemini"));
    assert!(!is_catalog_aggregator("provider-minimax", "minimax"));
}

#[test]
fn recommended_marks_strictly_latest_generation_canonical_models() {
    let io = MemoryIo::default();
    let res = enrich_catalog(
        &io,
        &json!({
            "requests": [
                {
                    "plugin_id": "provider-openai",
                    "provider_id": "openai",
                    "default_protocols": ["openai"],
                    "models": [
                        {"id": "gpt-3.5-turbo"},
                        {"id": "gpt-4"},
                        {"id": "gpt-4o"},
                        {"id": "gpt-4o-mini"},
                        {"id": "gpt-4.1"},
                        {"id": "gpt-5"},
                        {"id": "gpt-5.2"},
                        {"id": "gpt-5.4"},
                        {"id": "gpt-5.4-2026-01-15"},
                        {"id": "gpt-5-mini"},
                        {"id": "gpt-5.4-mini"},
                        {"id": "o1"},
                        {"id": "o3"},
                        {"id": "o4-mini"},
                        {"id": "o3-mini"}
                    ]
                },
                {
                    "plugin_id": "provider-anthropic",
                    "provider_id": "anthropic",
                    "default_protocols": ["anthropic"],
                    "models": [
                        {"id": "claude-3-5-sonnet"},
                        {"id": "claude-3-7-sonnet"},
                        {"id": "claude-sonnet-4-5"},
                        {"id": "claude-sonnet-4-6"},
                        {"id": "claude-opus-4-6"},
                        {"id": "claude-opus-4-7"},
                        {"id": "claude-opus-4-7-20260115"},
                        {"id": "claude-haiku-4-5"}
                    ]
                },
                {
                    "plugin_id": "provider-gemini",
                    "provider_id": "gemini",
                    "default_protocols": ["gemini"],
                    "models": [
                        {"id": "gemini-1.5-pro"},
                        {"id": "gemini-2.0-flash"},
                        {"id": "gemini-2.5-pro"},
                        {"id": "gemini-2.5-pro-preview"},
                        {"id": "gemini-2.5-pro-preview-05-06"},
                        {"id": "gemini-3-pro"},
                        {"id": "gemini-2.5-flash"},
                        {"id": "gemini-2.5-flash-preview-04-17"}
                    ]
                },
                {
                    "plugin_id": "provider-openrouter",
                    "provider_id": "openrouter",
                    "is_aggregator": true,
                    "default_protocols": ["openai"],
                    "models": [
                        {"id": "deepseek/deepseek-v2"},
                        {"id": "deepseek/deepseek-v3"},
                        {"id": "deepseek/deepseek-v3-0324"},
                        {"id": "deepseek/deepseek-v3.2"},
                        {"id": "deepseek/deepseek-v4"},
                        {"id": "deepseek/deepseek-chat"},
                        {"id": "z-ai/glm-4"},
                        {"id": "z-ai/glm-4.5"},
                        {"id": "z-ai/glm-5"},
                        {"id": "z-ai/glm-5.3"},
                        {"id": "moonshotai/moonshot-v1-32k"},
                        {"id": "moonshotai/kimi-k2.5"},
                        {"id": "moonshotai/kimi-k3.1"},
                        {"id": "minimax/abab6.5-chat"},
                        {"id": "minimax/minimax-m2"},
                        {"id": "minimax/minimax-m3"},
                        {"id": "qwen/qwen2.5-72b"},
                        {"id": "qwen/qwen3-plus"},
                        {"id": "qwen/qwen4-plus"},
                        {"id": "x-ai/grok-2"},
                        {"id": "x-ai/grok-3"},
                        {"id": "x-ai/grok-4.5"}
                    ]
                }
            ]
        }),
    )
    .expect("enrich");

    let rec_ids = |idx: usize| -> Vec<String> {
        res["results"][idx]["models"]
            .as_array()
            .expect("models")
            .iter()
            .filter(|m| m["recommended"] == true)
            .filter_map(|m| m["id"].as_str().map(str::to_string))
            .collect()
    };

    assert_eq!(rec_ids(0), vec!["gpt-5.4", "gpt-5.4-mini", "o3", "o4-mini"]);
    assert_eq!(
        rec_ids(1),
        vec!["claude-sonnet-4-6", "claude-opus-4-7", "claude-haiku-4-5"]
    );
    assert_eq!(rec_ids(2), vec!["gemini-3-pro", "gemini-2.5-flash"]);
    assert_eq!(
        rec_ids(3),
        vec![
            "deepseek/deepseek-v4",
            "deepseek/deepseek-chat",
            "z-ai/glm-5.3",
            "moonshotai/kimi-k3.1",
            "minimax/minimax-m3",
            "qwen/qwen4-plus",
            "x-ai/grok-4.5",
        ]
    );
}

#[test]
fn offline_reasoning_matrix_covers_all_major_model_families() {
    assert_eq!(
        offline_reasoning_profile("fable-5"),
        Some(OfflineReasoningProfile::Reasoning(vec![
            "low".into(),
            "medium".into(),
            "high".into(),
            "xhigh".into(),
            "max".into(),
        ]))
    );
    assert_eq!(
        offline_reasoning_profile("mythos-5"),
        Some(OfflineReasoningProfile::Reasoning(vec![
            "low".into(),
            "medium".into(),
            "high".into(),
            "xhigh".into(),
            "max".into(),
        ]))
    );
    assert_eq!(
        offline_reasoning_profile("claude-opus-4-5"),
        Some(OfflineReasoningProfile::Reasoning(vec![
            "low".into(),
            "medium".into(),
            "high".into(),
        ]))
    );
    assert_eq!(
        offline_reasoning_profile("gpt-5.1-codex-max"),
        Some(OfflineReasoningProfile::Reasoning(vec![
            "low".into(),
            "medium".into(),
            "high".into(),
            "xhigh".into(),
        ]))
    );
    assert_eq!(
        offline_reasoning_profile("gemini-4-neon"),
        Some(OfflineReasoningProfile::Reasoning(vec![
            "low".into(),
            "medium".into(),
            "high".into(),
            "xhigh".into(),
        ]))
    );
    assert_eq!(
        offline_reasoning_profile("gemini-2.5-flash"),
        Some(OfflineReasoningProfile::Reasoning(vec![
            "none".into(),
            "low".into(),
            "medium".into(),
            "high".into(),
            "max".into(),
        ]))
    );
    assert_eq!(
        offline_reasoning_profile("glm-5.4"),
        Some(OfflineReasoningProfile::Reasoning(vec![
            "low".into(),
            "high".into(),
            "max".into(),
        ]))
    );
    assert_eq!(
        offline_reasoning_profile("minimax-m4"),
        Some(OfflineReasoningProfile::Reasoning(vec![
            "low".into(),
            "medium".into(),
            "high".into(),
            "xhigh".into(),
            "max".into(),
        ]))
    );
    assert_eq!(
        offline_reasoning_profile("kimi-k3.1"),
        Some(OfflineReasoningProfile::Reasoning(vec![
            "low".into(),
            "medium".into(),
            "high".into(),
            "max".into(),
        ]))
    );
    assert_eq!(
        offline_reasoning_profile("qwen4-plus"),
        Some(OfflineReasoningProfile::Reasoning(vec![
            "none".into(),
            "low".into(),
            "high".into(),
            "xhigh".into(),
        ]))
    );
    assert_eq!(
        offline_reasoning_profile("grok-4.5"),
        Some(OfflineReasoningProfile::Reasoning(vec![
            "low".into(),
            "medium".into(),
            "high".into(),
            "xhigh".into(),
        ]))
    );
    assert_eq!(
        offline_reasoning_profile("doubao-seed-2.0"),
        Some(OfflineReasoningProfile::Reasoning(vec![
            "minimal".into(),
            "low".into(),
            "medium".into(),
            "high".into(),
        ]))
    );
    assert_eq!(
        offline_reasoning_profile("step-3.7"),
        Some(OfflineReasoningProfile::Reasoning(vec![
            "low".into(),
            "medium".into(),
            "high".into(),
        ]))
    );
    assert_eq!(
        offline_reasoning_profile("mimo-v2.6-pro"),
        Some(OfflineReasoningProfile::Reasoning(Vec::new()))
    );
    assert_eq!(
        offline_reasoning_profile("meta/muse-ember-1.1"),
        Some(OfflineReasoningProfile::Reasoning(vec![
            "minimal".into(),
            "low".into(),
            "medium".into(),
            "high".into(),
            "xhigh".into(),
            "max".into(),
        ]))
    );
    assert_eq!(
        offline_reasoning_profile("meta/muse-spark-1.3-contributor"),
        Some(OfflineReasoningProfile::Reasoning(vec![
            "minimal".into(),
            "low".into(),
            "medium".into(),
            "high".into(),
            "xhigh".into(),
        ]))
    );
    assert_eq!(
        offline_reasoning_profile("meta/muse-spark-open"),
        Some(OfflineReasoningProfile::Reasoning(vec![
            "low".into(),
            "medium".into(),
            "high".into(),
            "xhigh".into(),
        ]))
    );
    assert_eq!(
        offline_reasoning_profile("gpt-4o"),
        Some(OfflineReasoningProfile::NonReasoning)
    );
}
