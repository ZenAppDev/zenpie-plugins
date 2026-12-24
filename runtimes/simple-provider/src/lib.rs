use serde::Deserialize;
use serde_json::{Map, Value, json};
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::{
    catalog::parse_openai_compatible_models,
    is_passthrough_protocol,
    provider::{
        AuthMethodSpec, DEFAULT_ANTHROPIC_VERSION, ProviderDescriptor, bearer_auth_headers,
        gemini_or_path_auth_headers, is_gemini_native_path, parse_simple_allowlist,
        resolve_aggregator_url,
    },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthMode {
    #[default]
    Bearer,
    PathAnthropic,
    GeminiOrPath,
}

#[derive(Debug, Clone, Deserialize)]
pub struct StaticModelGroup {
    pub protocol: String,
    pub ids: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ProbeRequestSpec {
    pub url: String,
    pub body: Value,
}

#[derive(Debug, Clone, Deserialize)]
pub struct StaticModelsSpec {
    pub owned_by: String,
    pub groups: Vec<StaticModelGroup>,
    #[serde(default)]
    pub probe_request: Option<ProbeRequestSpec>,
    #[serde(default)]
    pub probe_error_prefix: Option<String>,
    #[serde(default)]
    pub success_message_suffix: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DeclarativeProviderSpec {
    pub runtime: String,
    pub id: String,
    pub plugin_id: String,
    pub display_name: String,
    pub brand_label: String,
    pub short_label: String,
    pub api_host: String,
    pub api_base: String,
    #[serde(default)]
    pub models_url: String,
    pub console_url: String,
    pub key_label: String,
    pub key_description: String,
    pub key_placeholder: String,
    pub allowlist_group: String,
    pub allowlist_description: String,
    pub test_description: String,
    #[serde(default)]
    pub models_error_prefix: String,
    pub status_summary: String,
    #[serde(default)]
    pub status_formats: Option<String>,
    #[serde(default)]
    pub aggregator: bool,
    #[serde(default)]
    pub region: Option<String>,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub key_prefixes: Vec<String>,
    pub protocols: Vec<String>,
    pub table_title: String,
    pub table_columns: [String; 3],
    pub table_rows: Vec<[String; 3]>,
    #[serde(default)]
    pub console_link_label: Option<String>,
    #[serde(default)]
    pub show_allowlist_in_summary: bool,
    pub api_key_only_msg: String,
    pub quota_unsupported_msg: String,
    #[serde(default)]
    pub auth_mode: AuthMode,
    #[serde(default)]
    pub routes: Vec<[String; 2]>,
    #[serde(default)]
    pub gemini_api_base: Option<String>,
    #[serde(default)]
    pub static_models: Option<StaticModelsSpec>,
    #[serde(default)]
    pub exclude_prefixes: Vec<String>,
    #[serde(default)]
    pub exclude_contains: Vec<String>,
    #[serde(default)]
    pub type_passthrough: bool,
    #[serde(default)]
    pub gemini_protocol_detect: bool,
    #[serde(default)]
    pub context_fields: Vec<String>,
    #[serde(default)]
    pub max_output_fields: Vec<String>,
    #[serde(default)]
    pub reasoning_contains: Vec<String>,
    #[serde(default)]
    pub vision_contains: Vec<String>,
    #[serde(default)]
    pub copy_capabilities_vision_and_tools: bool,
}

impl DeclarativeProviderSpec {
    pub fn parse_json(bytes: &[u8]) -> Result<Self, String> {
        let spec: Self = serde_json::from_slice(bytes).map_err(|e| format!("spec.json: {e}"))?;
        if spec.runtime != "simple-provider" {
            return Err(format!(
                "expected runtime simple-provider, got {}",
                spec.runtime
            ));
        }
        if spec.id.is_empty() || spec.plugin_id.is_empty() || spec.protocols.is_empty() {
            return Err("spec.json missing required identity fields".into());
        }
        if spec.routes.is_empty() {
            return Err("spec.json routes must not be empty".into());
        }
        if spec.static_models.is_none() && spec.models_url.is_empty() {
            return Err("spec.json requires models_url or static_models".into());
        }
        Ok(spec)
    }

    pub fn is_allowed_method(&self, method: &str, gateway_path: &str) -> bool {
        if self.gemini_api_base.is_some() && is_gemini_native_path(gateway_path) {
            method.eq_ignore_ascii_case("POST") || method.eq_ignore_ascii_case("GET")
        } else {
            method.eq_ignore_ascii_case("POST")
        }
    }

    pub fn upstream_url(&self, gateway_path: &str) -> Option<String> {
        let routes: Vec<(&str, &str)> = self
            .routes
            .iter()
            .map(|[g, u]| (g.as_str(), u.as_str()))
            .collect();
        if let Some(gemini_base) = self.gemini_api_base.as_deref() {
            resolve_aggregator_url(gateway_path, gemini_base, &routes)
        } else {
            zenpie_plugins_kit::provider::match_upstream_url(gateway_path, &routes)
                .map(str::to_string)
        }
    }

    pub fn auth_headers(
        &self,
        client_headers: &Value,
        api_key: &str,
        gateway_path: &str,
    ) -> Vec<Value> {
        match self.auth_mode {
            AuthMode::Bearer => bearer_auth_headers(client_headers, api_key),
            AuthMode::PathAnthropic => zenpie_plugins_kit::provider::auth_headers_for_path(
                client_headers,
                api_key,
                gateway_path,
                DEFAULT_ANTHROPIC_VERSION,
            ),
            AuthMode::GeminiOrPath => gemini_or_path_auth_headers(
                client_headers,
                api_key,
                gateway_path,
                DEFAULT_ANTHROPIC_VERSION,
            ),
        }
    }

    pub fn providers_payload(&self) -> Value {
        let protocols: Vec<&str> = self.protocols.iter().map(String::as_str).collect();
        let aliases: Vec<&str> = self.aliases.iter().map(String::as_str).collect();
        let prefixes: Vec<&str> = self.key_prefixes.iter().map(String::as_str).collect();
        let mut desc = ProviderDescriptor::new(
            &self.id,
            &self.display_name,
            &self.id,
            &protocols,
            &["api_key"],
            false,
        )
        .brand_label(&self.brand_label)
        .short_label(&self.short_label)
        .aliases(&aliases)
        .default_base_url(&self.api_base)
        .console_url(&self.console_url)
        .auth_methods(&[AuthMethodSpec::api_key()]);
        if self.aggregator {
            desc = desc.aggregator(true);
        }
        if let Some(region) = self.region.as_deref() {
            desc = desc.region(region);
        }
        if !prefixes.is_empty() {
            desc = desc.key_prefixes(&prefixes);
        }
        Value::Array(vec![desc.into_value()])
    }

    pub fn describe(&self, settings_val: Option<&Value>) -> Value {
        let mut section_children = vec![json!({
            "type": "table",
            "columns": self.table_columns,
            "rows": self.table_rows,
        })];
        if let Some(link_label) = self.console_link_label.as_deref() {
            section_children.push(json!({
                "type": "form",
                "children": [{
                    "type": "link",
                    "label": link_label,
                    "url": self.console_url,
                }]
            }));
        }
        let summary = if self.show_allowlist_in_summary {
            let count = settings_val
                .and_then(parse_simple_allowlist)
                .map_or(0, |l| l.len());
            if count == 0 {
                format!("{} 已就绪 · 全部模型", self.display_name)
            } else {
                format!("{} 已就绪 · 白名单 {count} 个", self.display_name)
            }
        } else {
            self.status_summary.clone()
        };
        let mut items = vec![json!({
            "label": "上游域名",
            "value": self.api_host,
            "tone": "ok",
            "mono": true,
        })];
        if let Some(formats) = self.status_formats.as_deref() {
            items.push(json!({
                "label": "支持格式",
                "value": formats,
                "tone": "neutral",
                "mono": false,
            }));
        }
        items.push(json!({
            "label": "密钥标识",
            "value": format!("{}/{}", self.plugin_id, self.id),
            "tone": "neutral",
            "mono": true,
        }));
        json!({
            "layout": "form_settings",
            "nodes": [
                {
                    "type": "section",
                    "title": self.table_title,
                    "children": section_children,
                }
            ],
            "config_schema": {
                "title": format!("{} 密钥与选项", self.brand_label),
                "description": format!("配置你的 {} API 密钥（加密保存在本机密钥库中）。", self.display_name),
                "module": "default",
                "fields": [
                    {
                        "key": "api_key",
                        "label": self.key_label,
                        "description": self.key_description,
                        "group": "密钥配置",
                        "kind": { "type": "secret", "pool": self.id },
                        "placeholder": self.key_placeholder,
                    },
                    {
                        "key": "models",
                        "label": "模型白名单",
                        "description": self.allowlist_description,
                        "group": self.allowlist_group,
                        "kind": { "type": "string_list" },
                        "advanced": true,
                    }
                ]
            },
            "actions": [
                {
                    "id": "test_connection",
                    "label": "测试连接",
                    "description": self.test_description,
                    "style": "default",
                }
            ],
            "status": {
                "summary": summary,
                "tone": "ok",
                "items": items,
                "notices": [],
            }
        })
    }

    pub fn static_models_payload(&self, allowlist: Option<&[String]>) -> Vec<Value> {
        let Some(cfg) = self.static_models.as_ref() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for group in &cfg.groups {
            for id in &group.ids {
                if let Some(allow) = allowlist
                    && !allow.iter().any(|a| a.trim() == id)
                {
                    continue;
                }
                out.push(json!({
                    "id": id,
                    "name": id,
                    "object": "model",
                    "owned_by": cfg.owned_by,
                    "protocols": [group.protocol],
                    "supported_apis": [group.protocol],
                }));
            }
        }
        out
    }

    pub fn parse_models(
        &self,
        body: &Value,
        allowlist: Option<&[String]>,
    ) -> Result<Vec<Value>, PluginError> {
        let base_protocols: Vec<&str> = if self.gemini_protocol_detect {
            self.protocols
                .iter()
                .map(String::as_str)
                .filter(|p| *p != "gemini")
                .collect()
        } else {
            self.protocols.iter().map(String::as_str).collect()
        };
        let mut out = parse_openai_compatible_models(
            body,
            &base_protocols,
            &self.api_host,
            false,
            allowlist,
        )?;
        if !self.exclude_prefixes.is_empty() || !self.exclude_contains.is_empty() {
            out.retain(|item| {
                let Some(id) = item.get("id").and_then(Value::as_str) else {
                    return true;
                };
                let lower = id.trim().to_ascii_lowercase();
                let bare = lower.rsplit_once('/').map_or(lower.as_str(), |(_, b)| b);
                let hit_prefix = self
                    .exclude_prefixes
                    .iter()
                    .any(|p| lower.starts_with(p) || bare.starts_with(p));
                let hit_contains = self
                    .exclude_contains
                    .iter()
                    .any(|c| lower.contains(c) || bare.contains(c));
                !hit_prefix && !hit_contains
            });
        }
        for item in &mut out {
            let Some(entry) = item.as_object_mut() else {
                continue;
            };
            if self.type_passthrough {
                match entry
                    .get("type")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .map(str::to_ascii_lowercase)
                    .as_deref()
                {
                    Some("embedding" | "embeddings") => {
                        let protos = vec!["embeddings".to_string()];
                        entry.remove("supported_apis");
                        zenpie_plugins_kit::provider::apply_pure_passthrough_metadata(
                            entry, &protos, &protos,
                        );
                        continue;
                    }
                    Some("rerank" | "reranker") => {
                        let protos = vec!["rerank".to_string()];
                        entry.remove("supported_apis");
                        zenpie_plugins_kit::provider::apply_pure_passthrough_metadata(
                            entry, &protos, &protos,
                        );
                        continue;
                    }
                    _ => {}
                }
            }
            let is_special = entry
                .get("protocols")
                .and_then(Value::as_array)
                .is_some_and(|arr| {
                    !arr.is_empty()
                        && arr
                            .iter()
                            .filter_map(Value::as_str)
                            .all(|p| matches!(p, "images" | "videos") || is_passthrough_protocol(p))
                });
            if is_special {
                continue;
            }
            let id_lower = entry
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_ascii_lowercase();
            let bare = id_lower
                .rsplit_once('/')
                .map_or(id_lower.as_str(), |(_, b)| b);
            if self.gemini_protocol_detect
                && (id_lower.starts_with("google/")
                    || bare.starts_with("gemini-")
                    || bare == "gemini"
                    || bare.starts_with("gemma-")
                    || bare.starts_with("learnlm-"))
                && let Some(protos) = entry.get_mut("protocols").and_then(Value::as_array_mut)
                && !protos.iter().any(|p| p.as_str() == Some("gemini"))
            {
                protos.push(json!("gemini"));
            }
            let src_caps = self
                .copy_capabilities_vision_and_tools
                .then(|| {
                    entry
                        .get("capabilities")
                        .and_then(Value::as_object)
                        .cloned()
                })
                .flatten();
            let reasoning = self.reasoning_contains.iter().any(|m| id_lower.contains(m));
            let vision = src_caps
                .as_ref()
                .and_then(|c| c.get("vision"))
                .and_then(Value::as_bool)
                .unwrap_or(false)
                || self.vision_contains.iter().any(|m| id_lower.contains(m));
            let tool_call = src_caps
                .as_ref()
                .and_then(|c| c.get("function_calling"))
                .and_then(Value::as_bool);
            if reasoning || vision || tool_call.is_some() {
                let caps = entry
                    .entry("capabilities".to_string())
                    .or_insert_with(|| json!({}));
                if let Some(c) = caps.as_object_mut() {
                    if vision {
                        c.insert("supports_images".into(), json!(true));
                    }
                    if let Some(tc) = tool_call {
                        c.insert("tool_call".into(), json!(tc));
                    }
                    if reasoning {
                        c.entry("reasoning").or_insert_with(|| json!(true));
                    }
                }
            }
            if !self.context_fields.is_empty() || !self.max_output_fields.is_empty() {
                let mut limit = Map::new();
                if let Some(ctx) = self
                    .context_fields
                    .iter()
                    .find_map(|k| entry.get(k).and_then(Value::as_u64))
                    .filter(|&n| n > 0)
                {
                    limit.insert("context".into(), json!(ctx));
                }
                if let Some(max_out) = self
                    .max_output_fields
                    .iter()
                    .find_map(|k| entry.get(k).and_then(Value::as_u64))
                    .filter(|&n| n > 0)
                {
                    limit.insert("output".into(), json!(max_out));
                }
                if !limit.is_empty() {
                    entry.insert("limit".into(), Value::Object(limit));
                }
            }
        }
        Ok(out)
    }
}

#[cfg(target_arch = "wasm32")]
fn load_spec() -> Result<&'static DeclarativeProviderSpec, PluginError> {
    use std::sync::OnceLock;
    static SPEC: OnceLock<Result<DeclarativeProviderSpec, String>> = OnceLock::new();
    SPEC.get_or_init(|| {
        let bytes = zenpie_plugin::guest::host::asset_read("spec.json")
            .map_err(|e| format!("读取 spec.json 失败：{e}"))?
            .ok_or_else(|| "缺少 assets/spec.json".to_string())?;
        DeclarativeProviderSpec::parse_json(&bytes)
    })
    .as_ref()
    .map_err(|e| PluginError::internal(e.clone()))
}

#[cfg(not(target_arch = "wasm32"))]
fn load_spec() -> Result<&'static DeclarativeProviderSpec, PluginError> {
    Err(PluginError::unsupported(
        "zenpie-runtime-simple-provider requires wasm32 runtime",
    ))
}

fn list_providers(_: Value) -> Option<Value> {
    result(load_spec().map(DeclarativeProviderSpec::providers_payload))
}

fn authorize(_: Value) -> Option<Value> {
    let msg = load_spec()
        .map(|s| s.api_key_only_msg.clone())
        .unwrap_or_else(|_| "仅支持通过 API 密钥接入".into());
    result(Err(PluginError::unsupported(msg)))
}

fn quota(_: Value) -> Option<Value> {
    let msg = load_spec()
        .map(|s| s.quota_unsupported_msg.clone())
        .unwrap_or_else(|_| "暂不提供余额查询接口".into());
    result(Err(PluginError::unsupported(msg)))
}

#[cfg(target_arch = "wasm32")]
mod wasm {
    use super::*;
    use zenpie_plugin::guest::host;
    use zenpie_plugins_kit::{
        check_non_blank_key, header, key_outcome, str_of,
        wasm::{
            ForwardCall, KeyedJsonReq, acquire_valid_key, bearer_json_headers, drop_req_body,
            fetch_json_with_keypool, forward_inference_call, pool_of, run_test_connection,
            settings,
            simple_provider::{SIMPLE_CALL_TIMEOUT_MS, SIMPLE_METADATA_TIMEOUT_MS},
        },
    };

    pub fn ui_describe(_: Value) -> Option<Value> {
        result(load_spec().map(|spec| {
            let s = if spec.show_allowlist_in_summary {
                Some(settings("default"))
            } else {
                None
            };
            spec.describe(s.as_ref())
        }))
    }

    pub fn models(args: Value) -> Option<Value> {
        result((|| {
            let spec = load_spec()?;
            let pool = pool_of(&args, &spec.id);
            let allowlist = parse_simple_allowlist(&settings("default"));
            let (key_id, key) =
                acquire_valid_key(&pool, |s| check_non_blank_key(s, &spec.display_name))?;
            if spec.static_models.is_some() {
                host::keypool_report(&pool, &key_id, "ok", None);
                return Ok(Value::Array(
                    spec.static_models_payload(allowlist.as_deref()),
                ));
            }
            let body = fetch_json_with_keypool(KeyedJsonReq {
                method: "GET",
                url: &spec.models_url,
                headers: bearer_json_headers(&key),
                body: None,
                timeout_ms: SIMPLE_METADATA_TIMEOUT_MS,
                pool: &pool,
                key_id: &key_id,
                error_prefix: &spec.models_error_prefix,
            })?;
            Ok(Value::Array(
                spec.parse_models(&body, allowlist.as_deref())?,
            ))
        })())
    }

    pub fn call(args: Value) -> Option<Value> {
        result((|| {
            let req = &args["req"];
            let spec = match load_spec() {
                Ok(s) => s,
                Err(e) => {
                    drop_req_body(req);
                    return Err(e);
                }
            };
            let method = req.get("method").and_then(Value::as_str).unwrap_or("POST");
            let gateway_path = str_of(req, "url");
            if !spec.is_allowed_method(method, gateway_path) {
                drop_req_body(req);
                return Err(PluginError::invalid_input(format!(
                    "{} 不支持方法 `{method}` 访问 `{gateway_path}`",
                    spec.plugin_id
                )));
            }
            let Some(url) = spec.upstream_url(gateway_path) else {
                drop_req_body(req);
                return Err(PluginError::invalid_input(format!(
                    "{} 不支持推理路径 `{gateway_path}`",
                    spec.plugin_id
                )));
            };
            let pool = pool_of(&args, &spec.id);
            let (key_id, key) =
                match acquire_valid_key(&pool, |s| check_non_blank_key(s, &spec.display_name)) {
                    Ok(pair) => pair,
                    Err(e) => {
                        drop_req_body(req);
                        return Err(e);
                    }
                };
            let upper_method = method.to_ascii_uppercase();
            forward_inference_call(
                ForwardCall {
                    req,
                    method: &upper_method,
                    url: &url,
                    headers: spec.auth_headers(&req["headers"], &key, gateway_path),
                    pool: &pool,
                    key_id: Some(&key_id),
                    default_timeout_ms: SIMPLE_CALL_TIMEOUT_MS,
                },
                key_outcome,
            )
        })())
    }

    pub fn ui_invoke_action(args: Value) -> Option<Value> {
        let Ok(spec) = load_spec() else {
            return result(Err(PluginError::internal("加载 spec.json 失败")));
        };
        if let Some(static_cfg) = spec.static_models.as_ref()
            && let Some(probe) = static_cfg.probe_request.as_ref()
        {
            return result((|| {
                let action = args
                    .get("call")
                    .unwrap_or(&args)
                    .get("action")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if action != "test_connection" {
                    return Err(PluginError::unsupported(format!(
                        "{} 不支持该操作",
                        spec.plugin_id
                    )));
                }
                let (key_id, key) =
                    acquire_valid_key(&spec.id, |s| check_non_blank_key(s, &spec.display_name))?;
                let _ = fetch_json_with_keypool(KeyedJsonReq {
                    method: "POST",
                    url: &probe.url,
                    headers: vec![header("authorization", &format!("Bearer {key}"))],
                    body: Some(&probe.body),
                    timeout_ms: SIMPLE_METADATA_TIMEOUT_MS,
                    pool: &spec.id,
                    key_id: &key_id,
                    error_prefix: probe_error_prefix(static_cfg, spec),
                })?;
                let count = spec
                    .static_models_payload(parse_simple_allowlist(&settings("default")).as_deref())
                    .len();
                let suffix = static_cfg
                    .success_message_suffix
                    .as_deref()
                    .unwrap_or("个模型");
                Ok(json!({
                    "ok": true,
                    "provider_id": spec.id,
                    "models_count": count,
                    "message": format!("{} 连接正常（可用 {count} {suffix}）", spec.display_name),
                }))
            })());
        }
        let err_msg = format!("{} 不支持该操作", spec.plugin_id);
        let id_slice = [spec.id.as_str()];
        run_test_connection(&args, &id_slice, &err_msg, |pid| {
            models(json!({ "provider-id": pid, "cred": {} }))
        })
    }

    fn probe_error_prefix<'a>(
        static_cfg: &'a StaticModelsSpec,
        spec: &'a DeclarativeProviderSpec,
    ) -> &'a str {
        static_cfg
            .probe_error_prefix
            .as_deref()
            .unwrap_or(&spec.models_error_prefix)
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod wasm {
    use super::*;

    pub fn ui_describe(_: Value) -> Option<Value> {
        result(Err(PluginError::unsupported("requires wasm32 runtime")))
    }

    pub fn models(_: Value) -> Option<Value> {
        result(Err(PluginError::unsupported("requires wasm32 runtime")))
    }

    pub fn call(_: Value) -> Option<Value> {
        result(Err(PluginError::unsupported("requires wasm32 runtime")))
    }

    pub fn ui_invoke_action(_: Value) -> Option<Value> {
        result(Err(PluginError::unsupported("requires wasm32 runtime")))
    }
}

zenpie_plugin::abi_section!("provider-plugin");
zenpie_plugin::export!("provider", "list-providers", list_providers);
zenpie_plugin::export!("provider", "authorize", authorize);
zenpie_plugin::export!("provider", "finish", authorize);
zenpie_plugin::export!("provider", "refresh", authorize);
zenpie_plugin::export!("provider", "models", wasm::models);
zenpie_plugin::export!("provider", "call", wasm::call);
zenpie_plugin::export!("provider", "quota", quota);
zenpie_plugin::export!("ui-decl", "describe", wasm::ui_describe);
zenpie_plugin::export!("ui-decl", "render-view", wasm::ui_describe);
zenpie_plugin::export!("ui-decl", "invoke-action", wasm::ui_invoke_action);
