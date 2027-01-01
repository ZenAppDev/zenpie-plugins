use serde_json::{Value, json};
use zenpie_plugin::guest::host;
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::wasm::cas::{cas_write_loop, read_cas_json};
use zenpie_plugins_kit::wasm::settings;
use zenpie_plugins_kit::{action_call, str_of};

use crate::calibrate::ContextPreview;
use crate::ledger::{
    PREVIEW_INDEX_KEY, PreviewIndex, TRACES_STORAGE_KEY, USAGE_STORAGE_KEY, UsageSettings,
    UsageTraceRecord, extract_preview_sections, preview_storage_key, store_preview_with_eviction,
};
use crate::preview::build_prompt_text_reply;
use crate::queries::{
    build_recorder_info, query_flow_with_ledger, query_list_traces, query_summary,
    query_trace_detail,
};
use crate::store::History;
use crate::ui::build_ui_describe;

fn current_settings() -> UsageSettings {
    UsageSettings::from_json(&settings("default"))
}

fn history() -> Result<History, PluginError> {
    History::load(host::storage_read).map(|(_, state)| state)
}

fn update_history(mutate: impl Fn(&mut History)) -> Result<(), PluginError> {
    if History::update(host::storage_read, host::storage_write, mutate)? {
        // 合并写成功后才可以移除旧明细，避免迁移中途失败造成丢失。
        host::storage_delete(TRACES_STORAGE_KEY)?;
    }
    Ok(())
}

fn load_preview_index() -> PreviewIndex {
    PreviewIndex::from_json(&read_cas_json(PREVIEW_INDEX_KEY).1)
}

fn update_preview_cas<R>(mutate: &mut dyn FnMut(&mut PreviewIndex) -> R) -> Result<R, PluginError> {
    let mut out = None;
    cas_write_loop(PREVIEW_INDEX_KEY, &mut |raw| {
        let mut state = PreviewIndex::from_json(&raw);
        out = Some(mutate(&mut state));
        state.to_json()
    })?;
    out.ok_or_else(|| PluginError::internal("预览存储并发写入未执行"))
}

fn clear_all_previews() -> Result<(), PluginError> {
    let Some(raw) = host::storage_read(PREVIEW_INDEX_KEY)? else {
        return Ok(());
    };
    let value = serde_json::from_slice(zenpie_plugins_kit::net::cas_unpack(&raw).1)
        .map_err(|_| PluginError::internal("预览索引解析失败"))?;
    let idx = PreviewIndex::from_json(&value);
    for id in &idx.ids {
        host::storage_delete(&preview_storage_key(id))?;
    }
    host::storage_delete(PREVIEW_INDEX_KEY)
}

pub fn on_event(args: Value) -> Option<Value> {
    result((|| {
        let event_type = str_of(&args, "event-type");
        let payload = args.get("payload").unwrap_or(&Value::Null);
        let cfg = current_settings();
        let Some(rec) = UsageTraceRecord::from_observer_event(event_type, payload, &cfg) else {
            if let Some(patch) = UsageTraceRecord::mcp_completion_patch(event_type, payload, &cfg) {
                update_history(|h| h.record(&patch, &cfg, true))?;
            }
            return Ok(Value::Null);
        };
        let req_id = rec.request_id.clone();
        update_history(|h| h.record(&rec, &cfg, false))?;

        if cfg.capture_prompt_preview
            && let Some(sections) = extract_preview_sections(payload, &cfg)
        {
            let preview = ContextPreview {
                request_id: req_id.clone(),
                sections,
            };
            if let Ok(bytes) = serde_json::to_vec(&preview.to_json()) {
                store_preview_with_eviction(
                    &req_id,
                    &bytes,
                    cfg.max_preview_entries,
                    host::storage_write,
                    |key| {
                        let _ = host::storage_delete(key);
                    },
                    |mut mutate| update_preview_cas(&mut mutate),
                );
            }
        }
        Ok(Value::Null)
    })())
}

pub fn flush(_: Value) -> Option<Value> {
    result(Ok(Value::Null))
}

pub fn ui_describe(_: Value) -> Option<Value> {
    let cfg = current_settings();
    result(history().map(|h| build_ui_describe(&h.ledger, &h.ring, &cfg)))
}

pub fn ui_render_view(_: Value) -> Option<Value> {
    ui_describe(Value::Null)
}

pub fn ui_invoke_action(args: Value) -> Option<Value> {
    let (call, action) = action_call(&args);
    let cfg = current_settings();
    result(invoke(call, action, &cfg))
}

fn invoke(call: &Value, action: &str, cfg: &UsageSettings) -> Result<Value, PluginError> {
    match action {
        "usage-recorder-info" => {
            let History { ledger, ring, .. } = history()?;
            Ok(build_recorder_info(cfg, &ledger, &ring))
        }
        "usage-summary" => {
            let History { ledger, ring, .. } = history()?;
            Ok(query_summary(&ledger, &ring, call))
        }
        "usage-list-traces" => {
            let ring = history()?.ring;
            let previews = load_preview_index();
            Ok(query_list_traces(&ring, &previews, call))
        }
        "usage-get-trace-detail" => {
            let ring = history()?.ring;
            let previews = load_preview_index();
            Ok(query_trace_detail(&ring, &previews, call))
        }
        "usage-get-prompt-text" => {
            if !cfg.capture_prompt_preview {
                clear_all_previews()?;
                return Ok(build_prompt_text_reply(cfg, None, call));
            }
            let req_id = str_of(call, "request_id").trim();
            let preview = if req_id.is_empty() {
                None
            } else {
                host::storage_read(&preview_storage_key(req_id))
                    .ok()
                    .flatten()
                    .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
                    .and_then(|v| ContextPreview::from_json(&v))
            };
            Ok(build_prompt_text_reply(cfg, preview.as_ref(), call))
        }
        "usage-flow-metrics" => {
            let h = history()?;
            Ok(query_flow_with_ledger(&h.ledger, &h.ring, call))
        }
        "usage-clear" => {
            let scope = str_of(call, "scope");
            clear_all_previews()?;
            match scope {
                "previews" => Ok(json!({
                    "ok": true,
                    "scope": "previews",
                    "message": "已清空内存上下文预览缓存。"
                })),
                "traces" => {
                    update_history(|h| h.ring.items.clear())?;
                    host::storage_delete(TRACES_STORAGE_KEY)?;
                    Ok(json!({
                        "ok": true,
                        "scope": "traces",
                        "message": "已清空请求历史与预览缓存。"
                    }))
                }
                _ => {
                    host::storage_delete(TRACES_STORAGE_KEY)?;
                    host::storage_delete(USAGE_STORAGE_KEY)?;
                    Ok(json!({
                        "ok": true,
                        "scope": "all",
                        "message": "已清空全部本地用量统计、请求历史与预览缓存。"
                    }))
                }
            }
        }
        other => Err(PluginError::invalid_input(format!(
            "用量记录插件不支持操作 `{other}`"
        ))),
    }
}
