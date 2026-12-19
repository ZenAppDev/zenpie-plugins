use serde_json::{Value, json};
use zenpie_plugin::guest::host;
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::net::wasm::{DirStore, http_json_follow};
use zenpie_plugins_kit::net::{Store, cas_pack, cas_unpack};
use zenpie_plugins_kit::wasm::settings;
use zenpie_plugins_kit::{action_call, retry_after_ms, str_of};

use crate::exec::COOLDOWN_STORAGE_KEY;
use crate::ui::describe_ui_with_stats;
use crate::{
    CALL_STATS_STORAGE_KEY, CallContextInfo, FETCH, SearchCallRecord, SearchCallStats, SearchIo,
    SearchOutcome, Source, WEB_SEARCH, apply_call_record, attach_telemetry, build_extract,
    build_telemetry, check_fetch_url, discover_tools_response, error_code_for, execute_search,
    is_source_cooling, load_call_stats, mcp_error_result, mcp_text_result, normalize_extract,
    retryable_for, search_key_outcome_for, should_fallback_anonymous, source_of, source_specs_json,
    sources, tool_descriptor,
};

const CAS_MAX_RETRIES: usize = 8;

fn update_cas_bytes(key: &str, mut update: impl FnMut(&[u8]) -> Option<Vec<u8>>) {
    for attempt in 0..CAS_MAX_RETRIES {
        let (ver, body) = match host::storage_read(key) {
            Ok(Some(raw)) => {
                let (v, b) = cas_unpack(&raw);
                (v, b.to_vec())
            }
            _ => (0, Vec::new()),
        };
        let Some(next) = update(&body) else {
            return;
        };
        match host::storage_write(key, &cas_pack(ver, &next)) {
            Ok(()) => return,
            Err(e) if e.code == "state-mismatch" && attempt + 1 < CAS_MAX_RETRIES => continue,
            Err(_) => return,
        }
    }
}

fn record_cooldown_cas(source_id: &str, cooldown_ms: u64, now_unix_secs: u64) {
    if now_unix_secs == 0 || cooldown_ms == 0 {
        return;
    }
    let until = now_unix_secs.saturating_add(cooldown_ms.div_ceil(1000));
    update_cas_bytes(COOLDOWN_STORAGE_KEY, |body| {
        let mut map = serde_json::from_slice::<Value>(body)
            .ok()
            .and_then(|val| val.as_object().cloned())
            .unwrap_or_default();
        map.retain(|_, v| v.as_u64().is_some_and(|u| u > now_unix_secs));
        map.insert(source_id.to_string(), json!(until));
        serde_json::to_vec(&Value::Object(map)).ok()
    });
}

fn record_call_stat_cas(rec: SearchCallRecord) {
    update_cas_bytes(CALL_STATS_STORAGE_KEY, |body| {
        let mut stats = SearchCallStats::from_bytes(body);
        apply_call_record(&mut stats, rec.clone());
        stats.to_bytes()
    });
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
) -> Result<SearchOutcome, PluginError> {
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

fn finalize_tool_call(
    tool: &str,
    ctx: &CallContextInfo,
    now_unix_secs: u64,
    outcome: Result<(Value, Option<String>, bool, Option<usize>), PluginError>,
) -> Value {
    let (res, source, cached, ok, results_count) = match outcome {
        Ok((out, src, cached, count)) => (mcp_text_result(&out), src, cached, true, count),
        Err(e) => (mcp_error_result(e.message), None, false, false, None),
    };
    record_call_stat_cas(SearchCallRecord {
        tool: tool.to_string(),
        mode: ctx.mode().to_string(),
        source: source.clone(),
        cached,
        agent: ctx.agent.clone(),
        caller_key_id: ctx.caller_key_id.clone(),
        ok,
        results_count,
        at_unix_secs: now_unix_secs,
    });
    let tel = build_telemetry(tool, ctx, source.as_deref(), cached, ok, results_count);
    attach_telemetry(res, tel)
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
    let ctx = CallContextInfo::from_args(&args);
    let s = settings("default");
    match tool {
        WEB_SEARCH => {
            let outcome = run_search(&s, arguments, now_unix_secs).map(|o| {
                let src = source_of(&o.payload);
                let count = o
                    .payload
                    .get("results")
                    .and_then(Value::as_array)
                    .map(Vec::len);
                (o.payload, src, o.cached, count)
            });
            result(Ok(finalize_tool_call(
                WEB_SEARCH,
                &ctx,
                now_unix_secs,
                outcome,
            )))
        }
        FETCH => {
            let outcome = run_fetch(&s, arguments, now_unix_secs).map(|out| {
                let src = source_of(&out);
                (out, src, false, None)
            });
            result(Ok(finalize_tool_call(FETCH, &ctx, now_unix_secs, outcome)))
        }
        other => result(Err(PluginError::invalid_input(format!(
            "tools-web-search 未知工具 `{other}`"
        )))),
    }
}

pub fn ui_describe(_args: Value) -> Option<Value> {
    let stats = load_call_stats(&DirStore);
    let desc = describe_ui_with_stats(&settings("default"), Some(&stats));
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
                        .payload
                        .get("results")
                        .and_then(Value::as_array)
                        .map_or(0, Vec::len);
                    result(Ok(json!({
                        "ok": true,
                        "source": out.payload["source"],
                        "results_count": count,
                        "message": format!("搜索连通成功（源：{}，返回 {count} 条结果）。", str_of(&out.payload, "source")),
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
