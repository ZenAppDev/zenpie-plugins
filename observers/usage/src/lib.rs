pub mod calibrate;
pub mod ledger;
pub mod mcp;
pub mod preview;
pub mod pricing;
pub mod queries;
pub mod scrub;
pub mod settings;
#[cfg(any(test, target_arch = "wasm32"))]
mod store;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_pricing;
pub mod trace;
pub mod ui;
#[cfg(target_arch = "wasm32")]
mod wasm;

#[cfg(not(target_arch = "wasm32"))]
use serde_json::Value;

pub use calibrate::{
    ContextBreakdown, ContextItem, ContextPart, ContextPreview, ContextPreviewSection, PromptPiece,
};
pub use ledger::{
    CellKey, DEFAULT_MAX_PREVIEWS, DEFAULT_MAX_TRACES, DEFAULT_RETENTION_DAYS, HourRollup,
    MAX_BUCKETS, MAX_PREVIEWS_CAP, MAX_RETENTION_DAYS, MAX_TRACES_CAP, MergeDelta,
    PREVIEW_INDEX_KEY, PREVIEW_KEY_PREFIX, PreviewIndex, RollupCell, TRACES_STORAGE_KEY, TraceRing,
    TraceToolCall, USAGE_STORAGE_KEY, UsageBucket, UsageLedger, UsageSettings, UsageTraceRecord,
    extract_preview_sections, is_legacy_mcp_noise_trace, is_mcp_control_method,
    is_mcp_noise_target, preview_storage_key, store_preview_with_eviction,
};
pub use preview::build_prompt_text_reply;
pub use queries::{
    build_recorder_info, query_flow_metrics, query_list_traces, query_summary, query_trace_detail,
};
pub use ui::{actions, build_status_view, build_ui_describe, config_schema};

zenpie_plugin::abi_section!("observer-plugin");
zenpie_plugin::export!("observer", "on-event", on_event);
zenpie_plugin::export!("observer", "flush", flush);
zenpie_plugin::export!("ui-decl", "describe", ui_describe);
zenpie_plugin::export!("ui-decl", "render-view", ui_render_view);
zenpie_plugin::export!("ui-decl", "invoke-action", ui_invoke_action);

#[cfg(target_arch = "wasm32")]
use wasm::{flush, on_event, ui_describe, ui_invoke_action, ui_render_view};

#[cfg(not(target_arch = "wasm32"))]
fn on_event(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn flush(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn ui_describe(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn ui_render_view(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn ui_invoke_action(_: Value) -> Option<Value> {
    None
}
