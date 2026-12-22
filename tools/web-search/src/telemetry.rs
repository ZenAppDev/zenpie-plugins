use serde_json::{Map, Value, json};
use zenpie_plugins_kit::net::{Store, cas_unpack};
use zenpie_plugins_kit::str_of;

use crate::WEB_SEARCH;

pub const META_TELEMETRY: &str = "zenpie/telemetry";
pub const CALL_STATS_STORAGE_KEY: &str = "mem.search.calls";
pub const MAX_RECENT_CALLS: usize = 8;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CallContextInfo {
    pub agent: Option<String>,
    pub caller_key_id: Option<String>,
    pub from_inference: bool,
}

impl CallContextInfo {
    pub fn from_args(args: &Value) -> Self {
        let non_empty = |ptr: &str| {
            args.pointer(ptr)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        Self {
            agent: non_empty("/ctx/agent"),
            caller_key_id: non_empty("/ctx/caller_key_id"),
            from_inference: args
                .pointer("/ctx/from_inference")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        }
    }

    pub fn mode(&self) -> &'static str {
        if self.from_inference {
            "emulated"
        } else {
            "mcp"
        }
    }

    pub fn mode_label(&self) -> &'static str {
        if self.from_inference {
            "MCP 模拟"
        } else {
            "MCP 直调"
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchCallRecord {
    pub tool: String,
    pub mode: String,
    pub source: Option<String>,
    pub cached: bool,
    pub agent: Option<String>,
    pub caller_key_id: Option<String>,
    pub ok: bool,
    pub results_count: Option<usize>,
    pub at_unix_secs: u64,
}

impl SearchCallRecord {
    fn to_json(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("tool".into(), json!(self.tool));
        obj.insert("mode".into(), json!(self.mode));
        if let Some(src) = &self.source {
            obj.insert("source".into(), json!(src));
        }
        obj.insert("cached".into(), json!(self.cached));
        if let Some(agent) = &self.agent {
            obj.insert("agent".into(), json!(agent));
        }
        if let Some(key_id) = &self.caller_key_id {
            obj.insert("caller_key_id".into(), json!(key_id));
        }
        obj.insert("ok".into(), json!(self.ok));
        if let Some(count) = self.results_count {
            obj.insert("results_count".into(), json!(count));
        }
        obj.insert("at_unix_secs".into(), json!(self.at_unix_secs));
        Value::Object(obj)
    }

    fn from_json(v: &Value) -> Option<Self> {
        let opt_str = |key: &str| {
            v.get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        let tool = opt_str("tool")?;
        let mode = opt_str("mode").unwrap_or_else(|| "mcp".into());
        Some(Self {
            tool,
            mode,
            source: opt_str("source"),
            cached: v.get("cached").and_then(Value::as_bool).unwrap_or(false),
            agent: opt_str("agent"),
            caller_key_id: opt_str("caller_key_id"),
            ok: v.get("ok").and_then(Value::as_bool).unwrap_or(false),
            results_count: v
                .get("results_count")
                .and_then(Value::as_u64)
                .and_then(|n| usize::try_from(n).ok()),
            at_unix_secs: v.get("at_unix_secs").and_then(Value::as_u64).unwrap_or(0),
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchCallStats {
    pub total: u64,
    pub emulated: u64,
    pub mcp: u64,
    pub cache_hits: u64,
    pub errors: u64,
    pub recent: Vec<SearchCallRecord>,
}

impl SearchCallStats {
    pub fn from_bytes(body: &[u8]) -> Self {
        let Ok(v) = serde_json::from_slice::<Value>(body) else {
            return Self::default();
        };
        let recent = v
            .get("recent")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(SearchCallRecord::from_json)
                    .take(MAX_RECENT_CALLS)
                    .collect()
            })
            .unwrap_or_default();
        Self {
            total: v.get("total").and_then(Value::as_u64).unwrap_or(0),
            emulated: v.get("emulated").and_then(Value::as_u64).unwrap_or(0),
            mcp: v.get("mcp").and_then(Value::as_u64).unwrap_or(0),
            cache_hits: v.get("cache_hits").and_then(Value::as_u64).unwrap_or(0),
            errors: v.get("errors").and_then(Value::as_u64).unwrap_or(0),
            recent,
        }
    }

    pub fn to_bytes(&self) -> Option<Vec<u8>> {
        let recent: Vec<Value> = self.recent.iter().map(SearchCallRecord::to_json).collect();
        serde_json::to_vec(&json!({
            "total": self.total,
            "emulated": self.emulated,
            "mcp": self.mcp,
            "cache_hits": self.cache_hits,
            "errors": self.errors,
            "recent": recent,
        }))
        .ok()
    }
}

pub fn load_call_stats(store: &dyn Store) -> SearchCallStats {
    store
        .read(CALL_STATS_STORAGE_KEY)
        .map(|raw| {
            let (_, body) = cas_unpack(&raw);
            SearchCallStats::from_bytes(body)
        })
        .unwrap_or_default()
}

pub fn apply_call_record(stats: &mut SearchCallStats, rec: SearchCallRecord) {
    stats.total = stats.total.saturating_add(1);
    if rec.mode == "emulated" {
        stats.emulated = stats.emulated.saturating_add(1);
    } else {
        stats.mcp = stats.mcp.saturating_add(1);
    }
    if rec.cached {
        stats.cache_hits = stats.cache_hits.saturating_add(1);
    }
    if !rec.ok {
        stats.errors = stats.errors.saturating_add(1);
    }
    stats.recent.insert(0, rec);
    stats.recent.truncate(MAX_RECENT_CALLS);
}

pub fn format_mode_label(mode: &str) -> &'static str {
    match mode {
        "emulated" => "MCP 模拟",
        "native" => "原生搜索",
        "mcp" => "MCP 直调",
        _ => "MCP",
    }
}

pub fn format_detail(
    tool: &str,
    ctx: &CallContextInfo,
    source: Option<&str>,
    cached: bool,
    ok: bool,
    results_count: Option<usize>,
) -> String {
    let mut parts = vec![format!("方式: {}", ctx.mode_label())];
    if let Some(agent) = ctx.agent.as_deref() {
        parts.push(format!("调用方: {agent}"));
    } else if let Some(key_id) = ctx.caller_key_id.as_deref() {
        parts.push(format!("调用方密钥: {key_id}"));
    }
    if let Some(src) = source.map(str::trim).filter(|s| !s.is_empty()) {
        parts.push(format!("来源: {src}"));
    }
    if tool == WEB_SEARCH && cached {
        parts.push("缓存命中".into());
    }
    if ok
        && tool == WEB_SEARCH
        && let Some(count) = results_count
    {
        parts.push(format!("{count} 条结果"));
    }
    if !ok {
        parts.push("失败".into());
    }
    parts.join(" · ")
}

pub fn format_recent_call(rec: &SearchCallRecord) -> String {
    let mut parts = vec![rec.tool.clone(), format_mode_label(&rec.mode).to_string()];
    if let Some(caller) = rec.agent.as_deref().or(rec.caller_key_id.as_deref()) {
        parts.push(caller.to_string());
    }
    if let Some(src) = rec.source.as_deref().filter(|s| !s.trim().is_empty()) {
        parts.push(src.to_string());
    }
    if rec.cached {
        parts.push("缓存".into());
    }
    if !rec.ok {
        parts.push("失败".into());
    } else if let Some(count) = rec.results_count {
        parts.push(format!("{count} 条"));
    }
    parts.join(" · ")
}

pub fn source_of(payload: &Value) -> Option<String> {
    let s = str_of(payload, "source").trim();
    (!s.is_empty()).then(|| s.to_string())
}

pub fn build_telemetry(
    tool: &str,
    ctx: &CallContextInfo,
    source: Option<&str>,
    cached: bool,
    ok: bool,
    results_count: Option<usize>,
    upstream_status: Option<u16>,
) -> Value {
    let clean_source = source.map(str::trim).filter(|s| !s.is_empty());
    let detail = format_detail(tool, ctx, clean_source, cached, ok, results_count);
    let mut obj = Map::new();
    if let Some(src) = clean_source {
        obj.insert("provider_plugin_id".into(), json!("tools-web-search"));
        obj.insert("provider_id".into(), json!(src));
        obj.insert("source".into(), json!(src));
    }
    if let Some(st) = upstream_status {
        obj.insert("upstream_status".into(), json!(st));
    }
    obj.insert("protocol".into(), json!("mcp"));
    obj.insert(
        "stop_reason".into(),
        json!(if ok { "completed" } else { "error" }),
    );
    obj.insert("web_search_mode".into(), json!(ctx.mode()));
    obj.insert("from_inference".into(), json!(ctx.from_inference));
    if tool == WEB_SEARCH {
        if !cached && ok {
            obj.insert("web_search_requests".into(), json!(1));
        }
        obj.insert("cached".into(), json!(cached));
    }
    if let Some(agent) = ctx.agent.as_deref() {
        obj.insert("caller_agent".into(), json!(agent));
    }
    if let Some(key_id) = ctx.caller_key_id.as_deref() {
        obj.insert("caller_key_id".into(), json!(key_id));
    }
    obj.insert("detail".into(), json!(detail));
    Value::Object(obj)
}

pub fn attach_telemetry(mut result: Value, telemetry: Value) -> Value {
    if let Some(root) = result.as_object_mut() {
        let meta = root
            .entry("_meta")
            .or_insert_with(|| Value::Object(Map::new()));
        if let Some(meta_obj) = meta.as_object_mut() {
            meta_obj.insert(META_TELEMETRY.into(), telemetry);
        }
    }
    result
}
