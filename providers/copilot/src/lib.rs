//! `provider-copilot`：订阅类供应商（GitHub Copilot，OAuth 设备码流程）。
//!
//! - `authorize` → `POST {github_base}/login/device/code`，返回 `{auth_id, user_code, verification_uri, interval}`；
//! - `finish` → `POST {github_base}/login/oauth/access_token`；授权未完成返回 `refused`（`authorization_pending`），
//!   成功返回凭据 `{"github_token": ...}`，由宿主以 `enc:v1:` 存进 KeyPool；
//! - `call` → 用 GitHub token 换短期 Copilot token（`{api_base}/copilot_internal/v2/token`，缓存于插件存储），
//!   再调用 `{copilot_base}/chat/completions`；上游 `401` 时刷新 token 重试一次（插件没有时钟，不靠过期时间判断）。

use serde_json::{Value, json};
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::str_of;

/// 设置（纯函数解析）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// OAuth App client id（必填）。
    pub client_id: String,
    /// GitHub 站点。
    pub github_base: String,
    /// GitHub API。
    pub api_base: String,
    /// Copilot API。
    pub copilot_base: String,
}

impl Settings {
    /// 从模块设置解析。
    pub fn from(v: &Value) -> Self {
        let s = |k: &str, d: &str| {
            v.get(k)
                .and_then(Value::as_str)
                .filter(|x| !x.is_empty())
                .unwrap_or(d)
                .trim_end_matches('/')
                .to_string()
        };
        Self {
            client_id: s("client_id", ""),
            github_base: s("github_base", "https://github.com"),
            api_base: s("api_base", "https://api.github.com"),
            copilot_base: s("copilot_base", "https://api.githubcopilot.com"),
        }
    }
}

/// `application/x-www-form-urlencoded` 编码。
pub fn form(pairs: &[(&str, &str)]) -> String {
    let enc = |s: &str| {
        s.bytes()
            .map(|b| match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                    (b as char).to_string()
                }
                b' ' => "+".to_string(),
                _ => format!("%{b:02X}"),
            })
            .collect::<String>()
    };
    pairs
        .iter()
        .map(|(k, v)| format!("{}={}", enc(k), enc(v)))
        .collect::<Vec<_>>()
        .join("&")
}

/// 设备码换 token 的响应解释（纯函数）。
pub fn interpret_token_response(v: &Value) -> Result<Value, PluginError> {
    if let Some(t) = v.get("access_token").and_then(Value::as_str) {
        return Ok(json!({"github_token": t}));
    }
    match str_of(v, "error") {
        "authorization_pending" | "slow_down" => {
            Err(PluginError::new("refused", str_of(v, "error")))
        }
        "expired_token" | "access_denied" => {
            Err(PluginError::new("needs-reauth", str_of(v, "error")))
        }
        other => Err(PluginError::internal(format!("换取 token 失败：{other}"))),
    }
}

zenpie_plugin::abi_section!("provider-plugin");
zenpie_plugin::export!("provider", "list-providers", list_providers);
zenpie_plugin::export!("provider", "authorize", authorize);
zenpie_plugin::export!("provider", "finish", finish);
zenpie_plugin::export!("provider", "refresh", unsupported);
zenpie_plugin::export!("provider", "models", unsupported);
zenpie_plugin::export!("provider", "call", call);
zenpie_plugin::export!("provider", "quota", unsupported);
zenpie_plugin::export!("ui-decl", "describe", describe);
zenpie_plugin::export!("ui-decl", "render-view", describe);
zenpie_plugin::export!("ui-decl", "invoke-action", unsupported);

fn unsupported(_: Value) -> Option<Value> {
    result(Err(PluginError::unsupported(
        "provider-copilot 不支持该操作",
    )))
}

fn list_providers(_: Value) -> Option<Value> {
    result(Ok(
        json!([{"id": "copilot", "kind": "copilot", "protocols": ["openai"], "auth": ["device_code"]}]),
    ))
}

fn describe(_: Value) -> Option<Value> {
    result(Ok(json!({"layout": "form_settings", "nodes": [
        {"type": "key_value", "label": "登录方式", "value": "GitHub 设备码（OAuth）"},
        {"type": "key_value", "label": "凭据", "value": "加密存于 KeyPool「copilot」"}
    ]})))
}

#[cfg(target_arch = "wasm32")]
mod wasm {
    use super::*;
    use zenpie_plugin::guest::host;
    use zenpie_plugins_kit::wasm::{http, load_json, save_json, settings};
    use zenpie_plugins_kit::{header, key_outcome, retry_after_ms};

    fn cfg() -> Result<Settings, PluginError> {
        let s = Settings::from(&settings("default"));
        if s.client_id.is_empty() {
            return Err(PluginError::invalid_input(
                "请先在插件设置中填写 GitHub OAuth App 的 client_id",
            ));
        }
        Ok(s)
    }

    fn post_form(url: &str, body: &str) -> Result<Value, PluginError> {
        let headers = vec![
            header("accept", "application/json"),
            header("content-type", "application/x-www-form-urlencoded"),
        ];
        let (status, _, raw) = http("POST", url, headers, Some(body.as_bytes()), 15_000)?;
        let v: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
        if status >= 400 {
            return Err(PluginError::internal(format!("{url} 返回 {status}")));
        }
        Ok(v)
    }

    pub fn authorize(_: Value) -> Option<Value> {
        result((|| {
            let s = cfg()?;
            let v = post_form(
                &format!("{}/login/device/code", s.github_base),
                &form(&[("client_id", &s.client_id), ("scope", "read:user")]),
            )?;
            Ok(json!({
                "auth_id": v["device_code"], "user_code": v["user_code"],
                "verification_uri": v["verification_uri"], "interval": v["interval"], "expires_in": v["expires_in"],
            }))
        })())
    }

    pub fn finish(args: Value) -> Option<Value> {
        result((|| {
            let s = cfg()?;
            let body = form(&[
                ("client_id", &s.client_id),
                ("device_code", str_of(&args, "auth-id")),
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
            ]);
            interpret_token_response(&post_form(
                &format!("{}/login/oauth/access_token", s.github_base),
                &body,
            )?)
        })())
    }

    /// 取（或刷新）短期 Copilot token。
    fn copilot_token(
        s: &Settings,
        pool: &str,
        key_id: &str,
        github_token: &str,
        force: bool,
    ) -> Result<String, PluginError> {
        let cache_key = format!("token-{key_id}");
        if !force && let Some(t) = load_json(&cache_key).get("token").and_then(Value::as_str) {
            return Ok(t.to_string());
        }
        let (status, headers, raw) = http(
            "GET",
            &format!("{}/copilot_internal/v2/token", s.api_base),
            vec![
                header("authorization", &format!("token {github_token}")),
                header("accept", "application/json"),
            ],
            None,
            15_000,
        )?;
        let (outcome, retry) = key_outcome(status, retry_after_ms(&headers));
        if status >= 400 {
            host::keypool_report(pool, key_id, outcome, retry);
            return Err(PluginError::new(
                if status == 401 || status == 403 {
                    "needs-reauth"
                } else {
                    "internal"
                },
                format!("换取 Copilot token 失败：{status}"),
            ));
        }
        let v: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
        let token = v
            .get("token")
            .and_then(Value::as_str)
            .ok_or_else(|| PluginError::internal("Copilot token 响应缺少 token"))?;
        let _ = save_json(&cache_key, &json!({"token": token}));
        Ok(token.to_string())
    }

    pub fn call(args: Value) -> Option<Value> {
        result((|| {
            let s = Settings::from(&settings("default"));
            let pool = {
                let p = str_of(&args["cred"], "pool");
                if p.is_empty() { "copilot" } else { p }.to_string()
            };
            let (key_id, secret) = host::keypool_acquire(&pool)?;
            let cred: Value = serde_json::from_str(&secret).unwrap_or(Value::Null);
            let github_token = str_of(&cred, "github_token").to_string();
            let req = &args["req"];
            // 401 时要重发一次，所以先把请求体读出来（控制面大小）
            let body = match req.get("body").and_then(Value::as_u64) {
                Some(h) => host::body_read_all(h as u32)?,
                None => Vec::new(),
            };
            let path = str_of(req, "url")
                .strip_prefix("/v1")
                .unwrap_or(str_of(req, "url"))
                .to_string();
            let mut force = false;
            loop {
                let token = copilot_token(&s, &pool, &key_id, &github_token, force)?;
                let mut headers = zenpie_plugins_kit::without_headers(
                    &req["headers"],
                    &["authorization", "host"],
                );
                headers.push(header("authorization", &format!("Bearer {token}")));
                headers.push(header("editor-version", "ZenPie/0.1.0"));
                headers.push(header("copilot-integration-id", "zenpie"));
                let resp = host::http_send(&json!({
                    "method": "POST", "url": format!("{}{}", s.copilot_base, path), "headers": headers,
                    "body": host::body_from_bytes(&body), "timeout-ms": 600_000,
                }))?;
                let status = resp.get("status").and_then(Value::as_u64).unwrap_or(0) as u16;
                if status == 401 && !force {
                    host::body_drop(resp.get("body").and_then(Value::as_u64).unwrap_or(0) as u32);
                    force = true;
                    continue;
                }
                let (outcome, retry) = key_outcome(status, retry_after_ms(&resp["headers"]));
                host::keypool_report(&pool, &key_id, outcome, retry);
                return Ok(resp);
            }
        })())
    }
}

#[cfg(target_arch = "wasm32")]
use wasm::{authorize, call, finish};

#[cfg(not(target_arch = "wasm32"))]
fn authorize(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn finish(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn call(_: Value) -> Option<Value> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_defaults_and_overrides() {
        let d = Settings::from(&json!({}));
        assert_eq!(d.copilot_base, "https://api.githubcopilot.com");
        assert!(d.client_id.is_empty());
        let o = Settings::from(&json!({"client_id": "abc", "github_base": "http://127.0.0.1:9/"}));
        assert_eq!(o.github_base, "http://127.0.0.1:9");
    }

    #[test]
    fn form_and_token_interpretation() {
        assert_eq!(
            form(&[("a", "x y"), ("grant_type", "urn:x:y")]),
            "a=x+y&grant_type=urn%3Ax%3Ay"
        );
        assert_eq!(
            interpret_token_response(&json!({"access_token": "gho_1"})).expect("ok"),
            json!({"github_token": "gho_1"})
        );
        assert_eq!(
            interpret_token_response(&json!({"error": "authorization_pending"}))
                .expect_err("pending")
                .code,
            "refused"
        );
        assert_eq!(
            interpret_token_response(&json!({"error": "expired_token"}))
                .expect_err("expired")
                .code,
            "needs-reauth"
        );
    }
}
