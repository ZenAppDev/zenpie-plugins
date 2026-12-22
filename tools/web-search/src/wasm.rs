use serde_json::{Value, json};
use zenpie_plugin::guest::host;
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::net::wasm::{DirStore, http_json_follow};
use zenpie_plugins_kit::net::{Store, cas_pack, cas_unpack};
use zenpie_plugins_kit::wasm::settings;
use zenpie_plugins_kit::{action_call, retry_after_ms, str_of};

use crate::ui::describe_ui_with_stats;
use crate::{
    CALL_STATS_STORAGE_KEY, CallContextInfo, FETCH, SearchCallRecord, SearchCallStats,
    SearchFailure, SearchIo, SearchOutcome, Source, WEB_SEARCH, apply_call_record,
    attach_telemetry, build_extract, build_telemetry, check_fetch_url, discover_tools_response,
    effective_search_status, error_code_for, execute_search, is_source_cooling, load_call_stats,
    mcp_error_result, mcp_text_result, normalize_extract, record_source_cooldown, retryable_for,
    search_key_outcome_for, should_fallback_anonymous, source_of, source_specs_json, sources,
    tool_descriptor,
};

const CAS_MAX_RETRIES: usize = 8;

fn update_cas_bytes(key: &str, update: &mut dyn FnMut(&[u8]) -> Option<Vec<u8>>) {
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

fn record_call_stat_cas(rec: SearchCallRecord) {
    update_cas_bytes(CALL_STATS_STORAGE_KEY, &mut |body| {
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

    fn update_cas_bytes(&self, key: &str, update: &mut dyn FnMut(&[u8]) -> Option<Vec<u8>>) {
        update_cas_bytes(key, update);
    }
}

fn run_search(
    module_settings: &Value,
    args: &Value,
    now_unix_secs: u64,
) -> Result<SearchOutcome, SearchFailure> {
    let io = WasmSearchIo { store: DirStore };
    execute_search(&io, module_settings, args, now_unix_secs)
}

fn run_fetch(
    module_settings: &Value,
    args: &Value,
    now_unix_secs: u64,
) -> Result<Value, SearchFailure> {
    let url = str_of(args, "url").trim().to_string();
    if let Err(msg) = check_fetch_url(&url) {
        return Err(SearchFailure {
            code: "invalid-input",
            message: msg,
            source: None,
            upstream_status: Some(400),
        });
    }
    let list: Vec<Source> = sources(module_settings)
        .into_iter()
        .filter(Source::supports_extract)
        .collect();
    if list.is_empty() {
        return Err(SearchFailure {
            code: "unsupported",
            message: "fetch 需要启用支持正文抓取的搜索源（AnySearch / Tavily / Exa）".into(),
            source: None,
            upstream_status: Some(501),
        });
    }
    let io = WasmSearchIo { store: DirStore };
    let timeout_ms = (45_000 / list.len().max(1) as u32).clamp(10_000, 25_000);
    let mut failures: Vec<String> = Vec::new();
    let mut last_code = "internal";
    let mut last_source: Option<String> = None;
    let mut last_status: Option<u16> = None;
    for src in &list {
        if src.pool.is_none() && is_source_cooling(io.store(), &src.id, now_unix_secs) {
            failures.push(format!("{}: 处于冷却期", src.id));
            last_code = "quota-exhausted";
            last_source = Some(src.id.clone());
            last_status = Some(429);
            continue;
        }
        let mut prev_key_id: Option<String> = None;
        for attempt in 0..2 {
            let lease = match &src.pool {
                Some(p) => match host::keypool_acquire(p) {
                    Ok(l) => {
                        if prev_key_id.as_deref() == Some(l.0.as_str()) {
                            failures.push(format!("{}: 密钥池无更多可用密钥", src.id));
                            last_code = "quota-exhausted";
                            last_source = Some(src.id.clone());
                            last_status = Some(429);
                            break;
                        }
                        Some((p.clone(), l))
                    }
                    Err(e) if attempt == 0 && should_fallback_anonymous(src, &e.code) => {
                        if is_source_cooling(io.store(), &src.id, now_unix_secs) {
                            failures.push(format!("{}: 处于冷却期", src.id));
                            last_code = "quota-exhausted";
                            last_source = Some(src.id.clone());
                            last_status = Some(429);
                            break;
                        }
                        None
                    }
                    Err(e) => {
                        failures.push(format!("{}: {}", src.id, e.message));
                        last_code = "quota-exhausted";
                        last_source = Some(src.id.clone());
                        last_status = Some(429);
                        break;
                    }
                },
                None => None,
            };
            let Some((method, req_url, headers, body)) =
                build_extract(src, &url, lease.as_ref().map(|(_, (_, s))| s.as_str()))
            else {
                break;
            };
            let report = |status: u16, h: &Value| -> &'static str {
                let (o, r) = search_key_outcome_for(&src.kind, status, retry_after_ms(h));
                if let Some((pool, (key_id, _))) = &lease {
                    host::keypool_report(pool, key_id, o, r);
                } else if matches!(o, "quota-exhausted" | "rate-limited" | "unauthorized")
                    && let Some(ms) = r
                {
                    record_source_cooldown(&io, &src.id, ms, now_unix_secs);
                }
                o
            };
            match http_json_follow(&method, &req_url, headers, body.as_ref(), timeout_ms, 2) {
                Ok((raw_status, h, v)) => {
                    let (status, embedded) = effective_search_status(&src.kind, raw_status, &v);
                    let outcome = report(status, &h);
                    if (200..300).contains(&status) {
                        if let Some(mut out) = normalize_extract(&src.kind, &v, &url) {
                            out["source"] = json!(src.id);
                            return Ok(out);
                        }
                        failures.push(format!("{}: extract 未返回正文", src.id));
                        last_code = "internal";
                        last_source = Some(src.id.clone());
                        last_status = Some(502);
                        break;
                    }
                    if attempt == 0
                        && let Some((_, (kid, _))) = &lease
                        && matches!(outcome, "quota-exhausted" | "unauthorized")
                    {
                        prev_key_id = Some(kid.clone());
                        continue;
                    }
                    let msg = embedded.unwrap_or_else(|| format!("{} 返回 {status}", src.id));
                    last_code = error_code_for(&src.kind, status);
                    last_source = Some(src.id.clone());
                    last_status = Some(status);
                    if !retryable_for(&src.kind, status) {
                        return Err(SearchFailure {
                            code: last_code,
                            message: msg,
                            source: last_source,
                            upstream_status: last_status,
                        });
                    }
                    failures.push(msg);
                    break;
                }
                Err(e) => {
                    report(503, &Value::Null);
                    failures.push(format!("{}: {}", src.id, e.message));
                    last_code = "internal";
                    last_source = Some(src.id.clone());
                    last_status = Some(502);
                    break;
                }
            }
        }
    }
    Err(SearchFailure {
        code: last_code,
        message: format!("全部搜索源均失败：{}", failures.join("；")),
        source: last_source,
        upstream_status: last_status,
    })
}

fn status_for_error_code(code: &str) -> u16 {
    match code {
        "invalid-input" => 400,
        "unauthorized" => 401,
        "quota-exhausted" => 429,
        "unsupported" => 501,
        "timeout" => 504,
        _ => 502,
    }
}

fn finalize_tool_call(
    tool: &str,
    ctx: &CallContextInfo,
    now_unix_secs: u64,
    outcome: Result<(Value, Option<String>, bool, Option<usize>), SearchFailure>,
) -> Value {
    let (res, source, cached, ok, results_count, upstream_status) = match outcome {
        Ok((out, src, cached, count)) => (
            mcp_text_result(&out),
            src,
            cached,
            true,
            count,
            (!cached).then_some(200),
        ),
        Err(err) => (
            mcp_error_result(err.message),
            err.source,
            false,
            false,
            None,
            Some(
                err.upstream_status
                    .unwrap_or_else(|| status_for_error_code(err.code)),
            ),
        ),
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
    let tel = build_telemetry(
        tool,
        ctx,
        source.as_deref(),
        cached,
        ok,
        results_count,
        upstream_status,
    );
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
                Err(e) => result(Err(PluginError::new(e.code, e.message))),
            }
        }
        other => result(Err(PluginError::unsupported(format!(
            "tools-web-search 不支持界面动作 `{other}`"
        )))),
    }
}
