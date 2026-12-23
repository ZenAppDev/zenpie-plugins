//! `tools-model-catalog`：基于纯 Rust Core Wasm 的模型目录与能力元数据插件（`tools` 多例槽位）。
//!
//! 职责边界：
//! - `Slot::Tools` 的 `discover-tools` 返回空列表 `{"tools": []}`，绝不污染 AI 模型的 `/mcp` 工具列表；
//! - 通过 `ui-decl#invoke-action` 暴露通用模型目录能力协议：
//!   - `model-catalog-info`：声明自身提供 `model-catalog` 能力；
//!   - `model-catalog-refresh`：通过 `http-send` + 分块 `body-read-chunk` 零 DOM 流式拉取 `https://models.dev/api.json` 并落盘紧凑索引；
//!   - `model-catalog-enrich`：按批次解析厂商/聚合器映射、上下文与输出上限、模态、价格、发布日期、同家族兄弟启发式补齐、离线推理档位矩阵、能力分类与未命中信号（`has_catalog_misses`）；
//!   - `model-catalog-pricing`：按 `(provider_id, model_ids)` 轻量批量查询目录刊例单价（美元 / 百万 Token，含缓存与分档费率），供网关实时计价兜底；
//!   - `model-catalog-status`：返回缓存模型数、厂商数、上次拉取时间、ETag 与源状态。

pub mod catalog;
pub mod enrich;
pub mod keys;
pub mod matrix;
pub mod parser;
#[cfg(test)]
mod tests;
pub mod ui;
#[cfg(target_arch = "wasm32")]
mod wasm;

use serde_json::{Value, json};

pub use catalog::{
    CatalogIo, CatalogMeta, DEFAULT_TTL_SECS, FORCE_MIN_INTERVAL_SECS, HttpStreamOutcome,
    IndexedCatalog, MODELS_DEV_URL, catalog_status, load_catalog, load_meta, query_model_prices,
    refresh_catalog, save_catalog_snapshot,
};
pub use enrich::enrich_catalog;
pub use parser::{
    CompactModelEntry, ModelLimit, ModelModalities, ModelPricing, ModelPricingTier,
    ModelsDevReasoning, ParsedCatalog, parse_models_dev_reader, parse_models_dev_slice,
};
pub use ui::describe_ui;

pub const PLUGIN_VERSION: &str = "0.0.8";

/// 声明模型目录能力元信息（供宿主动态发现，无需硬编码插件 ID）。
pub fn backend_info_json() -> Value {
    json!({
        "capability": "model-catalog",
        "label": "模型目录与能力元数据（models.dev）",
        "source": "models.dev",
        "version": PLUGIN_VERSION,
        "catalog_url": MODELS_DEV_URL,
        "ttl_secs": DEFAULT_TTL_SECS,
    })
}

/// 不向 `/mcp` 反射任何 AI 工具。
pub fn discover_tools_response() -> Value {
    json!({ "tools": [] })
}

// ---------- Core Wasm ABI 1.0 导出（原生目标提供空桩） ----------

zenpie_plugin::abi_section!("tools-plugin");

zenpie_plugin::export!("tools", "discover-tools", w_discover_tools);
zenpie_plugin::export!("tools", "load-tool-schema", w_load_tool_schema);
zenpie_plugin::export!("tools", "call-tool", w_call_tool);
zenpie_plugin::export!("ui-decl", "describe", w_ui_describe);
zenpie_plugin::export!("ui-decl", "render-view", w_ui_render);
zenpie_plugin::export!("ui-decl", "invoke-action", w_ui_invoke);

#[cfg(target_arch = "wasm32")]
fn w_discover_tools(args: Value) -> Option<Value> {
    wasm::discover_tools(args)
}
#[cfg(target_arch = "wasm32")]
fn w_load_tool_schema(args: Value) -> Option<Value> {
    wasm::load_tool_schema(args)
}
#[cfg(target_arch = "wasm32")]
fn w_call_tool(args: Value) -> Option<Value> {
    wasm::call_tool(args)
}
#[cfg(target_arch = "wasm32")]
fn w_ui_describe(args: Value) -> Option<Value> {
    wasm::ui_describe(args)
}
#[cfg(target_arch = "wasm32")]
fn w_ui_render(args: Value) -> Option<Value> {
    wasm::ui_describe(args)
}
#[cfg(target_arch = "wasm32")]
fn w_ui_invoke(args: Value) -> Option<Value> {
    wasm::invoke_action(args)
}

#[cfg(not(target_arch = "wasm32"))]
fn w_discover_tools(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn w_load_tool_schema(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn w_call_tool(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn w_ui_describe(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn w_ui_render(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn w_ui_invoke(_: Value) -> Option<Value> {
    None
}
