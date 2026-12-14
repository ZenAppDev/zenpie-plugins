//! Wasm 运行期绑定：`tools`（`discover-tools` / `load-tool-schema` / `call-tool`）与 `ui-decl`。

use serde_json::{Value, json};
use zenpie_plugin::guest::host;
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::net::wasm::{DirStore, http_json_follow};
use zenpie_plugins_kit::net::{Store, cas_pack, cas_unpack};
use zenpie_plugins_kit::wasm::settings;
use zenpie_plugins_kit::{action_call, retry_after_ms, str_of};

use crate::exec::COOLDOWN_STORAGE_KEY;
use crate::{
    FETCH, SearchIo, Source, WEB_SEARCH, build_extract, check_fetch_url, describe_ui,
    discover_tools_response, error_code_for, execute_search, is_source_cooling, mcp_error_result,
    mcp_text_result, normalize_extract, retryable_for, search_key_outcome_for,
    should_fallback_anonymous, source_specs_json, sources, tool_descriptor,
};

const CAS_MAX_RETRIES: usize = 8;

/// Wasm 侧对 `mem.search.cool` 执行乐观 CAS 冷却写入，避免并发 `web_search` / `fetch` 互相覆盖。
fn record_cooldown_cas(source_id: &str, cooldown_ms: u64, now_unix_secs: u64) {
    if now_unix_secs == 0 || cooldown_ms == 0 {
        return;
    }
    let until = now_unix_secs.saturating_add(cooldown_ms.div_ceil(1000));
    for attempt in 0..CAS_MAX_RETRIES {
        let (ver, mut map) = match host::storage_read(COOLDOWN_STORAGE_KEY) {
            Ok(Some(raw)) => {
                let (v, body) = cas_unpack(&raw);
                let m = serde_json::from_slice::<Value>(body)
                    .ok()
                    .and_then(|val| val.as_object().cloned())
                    .unwrap_or_default();
                (v, m)
            }
            _ => (0, serde_json::Map::new()),
        };
        map.retain(|_, v| v.as_u64().is_some_and(|u| u > now_unix_secs));
        map.insert(source_id.to_string(), json!(until));
        let payload = serde_json::to_vec(&Value::Object(map)).unwrap_or_default();
        match host::storage_write(COOLDOWN_STORAGE_KEY, &cas_pack(ver, &payload)) {
            Ok(()) => return,
            Err(e) if e.code == "state-mismatch" && attempt + 1 < CAS_MAX_RETRIES => continue,
            Err(_) => return,
        }
    }
}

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

fn run_search(
    module_settings: &Value,
    args: &Value,
    now_unix_secs: u64,
) -> Result<Value, PluginError> {
    let io = WasmSearchIo { store: DirStore };
    execute_search(&io, module_settings, args, now_unix_secs)
        .map_err(|(code, msg)| PluginError::new(code, msg))
}

fn run_fetch(
    module_settings: &Value,
    args: &Value,
    now_unix_secs: u64,
) -> Result<Value, PluginError> {
    let url = str_of(args, "url").trim().to_string();
    check_fetch_url(&url).map_err(PluginError::invalid_input)?;
    let list: Vec<Source> = sources(module_settings)
        .into_iter()
        .filter(Source::supports_extract)
        .collect();
    if list.is_empty() {
        return Err(PluginError::unsupported(
            "fetch 需要启用支持正文抓取的搜索源（AnySearch / Tavily / Exa）",
        ));
    }
    let store = DirStore;
    let mut failures: Vec<String> = Vec::new();
    let mut last_code = "internal";
    for src in &list {
        if src.pool.is_none() && is_source_cooling(&store, &src.id, now_unix_secs) {
            failures.push(format!("{}: 处于冷却期", src.id));
            last_code = "quota-exhausted";
            continue;
        }
        let lease = match &src.pool {
            Some(p) => match host::keypool_acquire(p) {
                Ok(l) => Some((p.clone(), l)),
                Err(e) if should_fallback_anonymous(src, &e.code) => {
                    if is_source_cooling(&store, &src.id, now_unix_secs) {
                        failures.push(format!("{}: 处于冷却期", src.id));
                        last_code = "quota-exhausted";
                        continue;
                    }
                    None
                }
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
            let (o, r) = search_key_outcome_for(&src.kind, status, retry_after_ms(h));
            if let Some((pool, (key_id, _))) = &lease {
                host::keypool_report(pool, key_id, o, r);
            } else if o == "rate-limited"
                && let Some(ms) = r
            {
                record_cooldown_cas(&src.id, ms, now_unix_secs);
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

pub fn discover_tools(_args: Value) -> Option<Value> {
    result(Ok(discover_tools_response()))
}

pub fn load_tool_schema(args: Value) -> Option<Value> {
    let tool = str_of(&args, "tool").trim();
    result(tool_descriptor(tool))
}

pub fn call_tool(args: Value) -> Option<Value> {
    let tool = str_of(&args, "tool").trim();
    let arguments = args.get("arguments").unwrap_or(&Value::Null);
    let now_unix_secs = args
        .pointer("/ctx/now_unix_secs")
        .or_else(|| arguments.get("now_unix_secs"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let s = settings("default");
    match tool {
        WEB_SEARCH => match run_search(&s, arguments, now_unix_secs) {
            Ok(out) => result(Ok(mcp_text_result(&out))),
            Err(e) => result(Ok(mcp_error_result(e.message))),
        },
        FETCH => match run_fetch(&s, arguments, now_unix_secs) {
            Ok(out) => result(Ok(mcp_text_result(&out))),
            Err(e) => result(Ok(mcp_error_result(e.message))),
        },
        other => result(Err(PluginError::invalid_input(format!(
            "tools-web-search 未知工具 `{other}`"
        )))),
    }
}

pub fn ui_describe(_args: Value) -> Option<Value> {
    let desc = describe_ui(&settings("default"));
    result(serde_json::to_value(desc).map_err(|e| PluginError::internal(e.to_string())))
}

pub fn invoke_action(args: Value) -> Option<Value> {
    let (call, action) = action_call(&args);
    match action {
        "source-specs" => result(Ok(source_specs_json())),
        "test_search" => {
            let query = call
                .pointer("/inputs/query")
                .or_else(|| call.get("query"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("zenpie");
            let s = settings("default");
            match run_search(&s, &json!({"query": query, "max_results": 3}), 0) {
                Ok(out) => {
                    let count = out
                        .get("results")
                        .and_then(Value::as_array)
                        .map_or(0, Vec::len);
                    result(Ok(json!({
                        "ok": true,
                        "source": out["source"],
                        "results_count": count,
                        "message": format!("搜索连通成功（源：{}，返回 {count} 条结果）。", str_of(&out, "source")),
                    })))
                }
                Err(e) => result(Err(e)),
            }
        }
        other => result(Err(PluginError::unsupported(format!(
            "tools-web-search 不支持界面动作 `{other}`"
        )))),
    }
}
