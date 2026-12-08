//! `provider-std`：标准协议模型供应商（`provider` 多例槽位）。
//!
//! 设置（模块 `default`）`instances` 中每个键是一个 provider id；未配置时内置 `openai` / `anthropic` / `gemini`：
//!
//! ```json
//! {"instances": {
//!   "openai":   {"kind": "openai",    "base_url": "https://api.openai.com"},
//!   "deepseek": {"kind": "openai",    "base_url": "https://api.deepseek.com"},
//!   "claude":   {"kind": "anthropic", "base_url": "https://api.anthropic.com"},
//!   "gemini":   {"kind": "gemini",    "base_url": "https://generativelanguage.googleapis.com/v1beta/openai"}
//! }}
//! ```
//!
//! `call` 从宿主 KeyPool（`cred.pool`，缺省为 provider id）领 Key，按协议设置鉴权头，
//! **请求体与响应体句柄原样直通**（字节不进 Wasm 内存），并按上游状态码回报 KeyPool：
//! `429` 冷却（遵循 `Retry-After`）、`401/403` 摘除、`5xx` 指数退避。跨源回退由网关负责。
//! 自定义 `base_url` 的主机需要用户在宿主界面授权（`granted-hosts`）。

use serde_json::{Value, json};
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::{header, join_url, without_headers};

/// 一个已解析的供应商实例。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Instance {
    /// id。
    pub id: String,
    /// `openai` / `anthropic` / `gemini`。
    pub kind: String,
    /// 基础地址。
    pub base_url: String,
}

impl Instance {
    /// 对外协议（路由按它过滤候选）。
    pub fn protocol(&self) -> &'static str {
        if self.kind == "anthropic" {
            "anthropic"
        } else {
            "openai"
        }
    }

    /// 网关路径（`/v1/...`）对应的上游地址：`gemini` 的 OpenAI 兼容端点自带版本前缀。
    pub fn upstream_url(&self, path: &str) -> String {
        let path = if self.kind == "gemini" {
            path.strip_prefix("/v1").unwrap_or(path)
        } else {
            path
        };
        join_url(&self.base_url, path)
    }

    /// 鉴权与协议头（先清掉客户端带来的同名头）。
    pub fn auth_headers(&self, client_headers: &Value, secret: &str) -> Vec<Value> {
        let mut h = without_headers(client_headers, &["authorization", "x-api-key", "host"]);
        match self.kind.as_str() {
            "anthropic" => {
                h.push(header("x-api-key", secret));
                if zenpie_plugins_kit::header_value(client_headers, "anthropic-version").is_none() {
                    h.push(header("anthropic-version", "2023-06-01"));
                }
            }
            _ => h.push(header("authorization", &format!("Bearer {secret}"))),
        }
        h
    }
}

fn builtin(id: &str) -> Option<Instance> {
    let (kind, base) = match id {
        "openai" => ("openai", "https://api.openai.com"),
        "anthropic" => ("anthropic", "https://api.anthropic.com"),
        "gemini" => (
            "gemini",
            "https://generativelanguage.googleapis.com/v1beta/openai",
        ),
        _ => return None,
    };
    Some(Instance {
        id: id.into(),
        kind: kind.into(),
        base_url: base.into(),
    })
}

/// 列出实例（纯函数）。
pub fn instances(settings: &Value) -> Vec<Instance> {
    match settings.get("instances").and_then(Value::as_object) {
        Some(map) if !map.is_empty() => map
            .iter()
            .map(|(id, v)| {
                let kind = v
                    .get("kind")
                    .and_then(Value::as_str)
                    .unwrap_or("openai")
                    .to_string();
                let base_url = v
                    .get("base_url")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or_else(|| builtin(&kind).map(|b| b.base_url))
                    .unwrap_or_default();
                Instance {
                    id: id.clone(),
                    kind,
                    base_url,
                }
            })
            .collect(),
        _ => ["openai", "anthropic", "gemini"]
            .iter()
            .filter_map(|id| builtin(id))
            .collect(),
    }
}

/// 按 id 查实例（纯函数）。
pub fn instance(settings: &Value, id: &str) -> Result<Instance, PluginError> {
    instances(settings)
        .into_iter()
        .find(|i| i.id == id)
        .ok_or_else(|| PluginError::invalid_input(format!("未知 provider `{id}`")))
}

/// 设置页声明（MasterDetail 模板）。
pub fn describe(settings: &Value) -> Value {
    let rows: Vec<Value> = instances(settings)
        .iter()
        .map(|i| json!([i.id, i.kind, i.base_url]))
        .collect();
    json!({"layout": "master_detail", "nodes": [
        {"type": "table", "columns": ["Provider", "协议", "地址"], "rows": rows}
    ]})
}

zenpie_plugin::abi_section!("provider-plugin");
zenpie_plugin::export!("provider", "list-providers", list_providers);
zenpie_plugin::export!("provider", "authorize", api_key_only);
zenpie_plugin::export!("provider", "finish", api_key_only);
zenpie_plugin::export!("provider", "refresh", api_key_only);
zenpie_plugin::export!("provider", "models", models);
zenpie_plugin::export!("provider", "call", call);
zenpie_plugin::export!("provider", "quota", api_key_only);
zenpie_plugin::export!("ui-decl", "describe", ui_describe);
zenpie_plugin::export!("ui-decl", "render-view", ui_describe);
zenpie_plugin::export!("ui-decl", "invoke-action", api_key_only);

fn api_key_only(_: Value) -> Option<Value> {
    result(Err(PluginError::unsupported(
        "provider-std 使用 API Key，经 KeyPool 管理凭据",
    )))
}

#[cfg(target_arch = "wasm32")]
mod wasm {
    use super::*;
    use zenpie_plugin::guest::host;
    use zenpie_plugins_kit::{key_outcome, retry_after_ms, str_of, wasm::settings};

    pub fn list_providers(_: Value) -> Option<Value> {
        let list: Vec<Value> = instances(&settings("default"))
            .iter()
            .map(|i| json!({"id": i.id, "kind": i.kind, "protocols": [i.protocol()], "auth": ["api_key"]}))
            .collect();
        result(Ok(Value::Array(list)))
    }

    fn pool_of(args: &Value) -> String {
        let p = str_of(&args["cred"], "pool");
        if p.is_empty() {
            str_of(args, "provider-id").to_string()
        } else {
            p.to_string()
        }
    }

    pub fn models(args: Value) -> Option<Value> {
        let outcome = (|| {
            let inst = instance(&settings("default"), str_of(&args, "provider-id"))?;
            let pool = pool_of(&args);
            let (key_id, secret) = host::keypool_acquire(&pool)?;
            let (status, headers, body) = zenpie_plugins_kit::wasm::http_json(
                "GET",
                &inst.upstream_url("/v1/models"),
                inst.auth_headers(&Value::Null, &secret),
                None,
                15_000,
            )?;
            let (outcome, retry) = key_outcome(status, retry_after_ms(&headers));
            host::keypool_report(&pool, &key_id, outcome, retry);
            if status >= 400 {
                return Err(PluginError::new(
                    if status == 429 {
                        "quota-exhausted"
                    } else {
                        "internal"
                    },
                    format!("上游返回 {status}"),
                ));
            }
            Ok(body.get("data").cloned().unwrap_or(body))
        })();
        result(outcome)
    }

    pub fn call(args: Value) -> Option<Value> {
        let outcome = (|| {
            let inst = instance(&settings("default"), str_of(&args, "provider-id"))?;
            let pool = pool_of(&args);
            let (key_id, secret) = host::keypool_acquire(&pool)?;
            let req = &args["req"];
            let upstream = json!({
                "method": req.get("method").and_then(Value::as_str).unwrap_or("POST"),
                "url": inst.upstream_url(str_of(req, "url")),
                "headers": inst.auth_headers(&req["headers"], &secret),
                // 句柄直通：客户端请求体不进 Wasm 内存
                "body": req.get("body").cloned().unwrap_or(Value::Null),
                "timeout-ms": req.get("timeout-ms").cloned().unwrap_or(json!(600_000)),
            });
            let resp = match host::http_send(&upstream) {
                Ok(r) => r,
                Err(e) => {
                    host::keypool_report(&pool, &key_id, "transient-error", None);
                    return Err(e);
                }
            };
            let status = resp.get("status").and_then(Value::as_u64).unwrap_or(0) as u16;
            let (outcome, retry) = key_outcome(status, retry_after_ms(&resp["headers"]));
            host::keypool_report(&pool, &key_id, outcome, retry);
            // 响应句柄原样交回网关（流式 SSE 直通）；状态码由网关决定是否跨源回退
            Ok(resp)
        })();
        result(outcome)
    }

    pub fn ui_describe(_: Value) -> Option<Value> {
        result(Ok(describe(&settings("default"))))
    }
}

#[cfg(target_arch = "wasm32")]
use wasm::{call, list_providers, models, ui_describe};

#[cfg(not(target_arch = "wasm32"))]
fn list_providers(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn models(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn call(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn ui_describe(_: Value) -> Option<Value> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use zenpie_plugins_kit::header_value;

    #[test]
    fn builtin_and_custom_instances() {
        let defaults = instances(&json!({}));
        assert_eq!(
            defaults.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
            ["openai", "anthropic", "gemini"]
        );
        let s = json!({"instances": {"deepseek": {"kind": "openai", "base_url": "https://api.deepseek.com/"}, "claude": {"kind": "anthropic"}}});
        let ds = instance(&s, "deepseek").expect("deepseek");
        assert_eq!(
            ds.upstream_url("/v1/chat/completions"),
            "https://api.deepseek.com/v1/chat/completions"
        );
        assert_eq!(
            instance(&s, "claude").expect("claude").base_url,
            "https://api.anthropic.com"
        );
        assert!(
            instance(&s, "openai").is_err(),
            "配置了 instances 后只认配置的"
        );
        let g = builtin("gemini").expect("gemini");
        assert_eq!(
            g.upstream_url("/v1/chat/completions"),
            "https://generativelanguage.googleapis.com/v1beta/openai/chat/completions"
        );
    }

    #[test]
    fn auth_headers_replace_client_credentials() {
        let client = json!([
            header("Authorization", "Bearer zpk_gateway_key"),
            header("content-type", "application/json")
        ]);
        let oa = builtin("openai")
            .expect("openai")
            .auth_headers(&client, "sk-up");
        let oa = Value::Array(oa);
        assert_eq!(
            header_value(&oa, "authorization").as_deref(),
            Some("Bearer sk-up"),
            "网关 Key 不得透传上游"
        );
        assert_eq!(
            header_value(&oa, "content-type").as_deref(),
            Some("application/json")
        );
        let an = Value::Array(
            builtin("anthropic")
                .expect("anthropic")
                .auth_headers(&client, "sk-ant"),
        );
        assert_eq!(header_value(&an, "x-api-key").as_deref(), Some("sk-ant"));
        assert!(header_value(&an, "authorization").is_none());
        assert_eq!(
            header_value(&an, "anthropic-version").as_deref(),
            Some("2023-06-01")
        );
        assert_eq!(builtin("anthropic").expect("a").protocol(), "anthropic");
    }
}
