//! Wasm 运行期绑定：`web_search` 与 `fetch`。

use serde_json::{Value, json};
use zenpie_plugin::PluginError;
use zenpie_plugin::guest::host;
use zenpie_plugins_kit::{retry_after_ms, str_of};

use crate::net::Store;
use crate::net::wasm::{DirStore, http_json_follow};

use super::*;

struct WasmSearchIo {
    store: DirStore,
}

impl SearchIo for WasmSearchIo {
    fn store(&self) -> &dyn Store {
        &self.store
    }

    fn acquire_key(&self, pool: &str) -> Result<(String, String), (String, String)> {
        host::keypool_acquire(pool).map_err(|e| (e.code, e.message))
    }

    fn report_key(&self, pool: &str, key_id: &str, outcome: &str, retry_after_ms: Option<u64>) {
        host::keypool_report(pool, key_id, outcome, retry_after_ms);
    }

    fn http_json(
        &self,
        method: &str,
        url: &str,
        headers: Vec<Value>,
        body: Option<&Value>,
        timeout_ms: u32,
    ) -> Result<(u16, Value, Value), String> {
        http_json_follow(method, url, headers, body, timeout_ms, 2).map_err(|e| e.message)
    }
}

/// `web_search`。
pub fn run_search(
    settings: &Value,
    args: &Value,
    now_unix_secs: u64,
) -> Result<Value, PluginError> {
    let io = WasmSearchIo { store: DirStore };
    execute_search(&io, settings, args, now_unix_secs)
        .map_err(|(code, msg)| PluginError::new(code, msg))
}

/// 按源顺序回退执行正文抓取（带跨主机重定向密钥剥离保护）。
pub fn run_fetch(settings: &Value, args: &Value) -> Result<Value, PluginError> {
    let url = str_of(args, "url").trim().to_string();
    check_fetch_url(&url).map_err(PluginError::invalid_input)?;
    let list: Vec<Source> = sources(settings)
        .into_iter()
        .filter(Source::supports_extract)
        .collect();
    if list.is_empty() {
        return Err(PluginError::unsupported(
            "fetch 需要启用支持 extract 的搜索源（AnySearch / Tavily / Exa）",
        ));
    }
    let mut failures: Vec<String> = Vec::new();
    let mut last_code = "internal";
    for src in &list {
        let lease = match &src.pool {
            Some(p) => match host::keypool_acquire(p) {
                Ok(l) => Some((p.clone(), l)),
                Err(e) if should_fallback_anonymous(src, &e.code) => None,
                Err(e) => {
                    failures.push(format!("{}: {}", src.id, e.message));
                    last_code = "quota-exhausted";
                    continue;
                }
            },
            None => None,
        };
        let Some((method, req_url, headers, body)) =
            build_extract(src, &url, lease.as_ref().map(|(_, (_, s))| s.as_str()))
        else {
            continue;
        };
        let report = |status: u16, h: &Value| {
            if let Some((pool, (key_id, _))) = &lease {
                let (o, r) = search_key_outcome_for(&src.kind, status, retry_after_ms(h));
                host::keypool_report(pool, key_id, o, r);
            }
        };
        match http_json_follow(&method, &req_url, headers, body.as_ref(), 30_000, 2) {
            Ok((status, h, v)) if status < 400 => {
                report(status, &h);
                if let Some(mut out) = normalize_extract(&src.kind, &v, &url) {
                    out["source"] = json!(src.id);
                    return Ok(out);
                }
                failures.push(format!("{}: extract 未返回正文", src.id));
                last_code = "internal";
            }
            Ok((status, h, _)) => {
                report(status, &h);
                let msg = format!("{} 返回 {status}", src.id);
                if !retryable_for(&src.kind, status) {
                    return Err(PluginError::new(error_code_for(&src.kind, status), msg));
                }
                failures.push(msg);
                last_code = error_code_for(&src.kind, status);
            }
            Err(e) => {
                report(503, &Value::Null);
                failures.push(format!("{}: {}", src.id, e.message));
                last_code = "internal";
            }
        }
    }
    Err(PluginError::new(
        last_code,
        format!("全部搜索源均失败：{}", failures.join("；")),
    ))
}
