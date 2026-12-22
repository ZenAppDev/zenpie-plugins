//! `router-auto`：ZenPie 独占路由插件（`router` 槽位）。
//!
//! 选路、协议分层、熔断与连续会话保持完整复用 [`router_shared`]，由本插件自行导出 ABI 符号；
//! 在此之上提供 `auto/<model>` 派生路由组，把多个供应商的
//! 同名模型自动组合成一条路由，详见 [`auto`]。

pub mod auto;

use serde_json::Value;
#[cfg(any(test, target_arch = "wasm32"))]
use serde_json::json;
use zenpie_plugin::result;

#[cfg(target_arch = "wasm32")]
use router_shared::wasm_host::WasmEnv;
#[cfg(target_arch = "wasm32")]
use zenpie_plugin::PluginError;

/// 设置页描述的选路上下文：宿主不传 `now_ms` 时不得把 `0` 当时间戳，
/// 否则缓存时间戳为 0 的来源会在每次 describe 都被重新拉取。
#[cfg(any(test, target_arch = "wasm32"))]
fn describe_route_ctx(now_ms: u64) -> Value {
    if now_ms == 0 {
        json!({"op": "list-models"})
    } else {
        json!({"op": "list-models", "now_ms": now_ms})
    }
}

#[cfg(target_arch = "wasm32")]
const ROUTER_STATE_KEY: &str = "mem.router-auto.state";

zenpie_plugin::abi_section!("router-plugin");
zenpie_plugin::export!("router", "select-candidates", wasm_select);
zenpie_plugin::export!("router", "on-outcome", wasm_on_outcome);
zenpie_plugin::export!("ui-decl", "describe", wasm_describe);
zenpie_plugin::export!("ui-decl", "render-view", wasm_describe);
zenpie_plugin::export!("ui-decl", "invoke-action", wasm_invoke_action);

#[cfg(target_arch = "wasm32")]
impl auto::CatalogEnv for WasmEnv {
    fn fetch_models(&self, source: &auto::Source) -> Result<Value, PluginError> {
        zenpie_plugin::guest::host::bus_invoke(
            &format!("provider:{}", source.plugin),
            "models",
            &json!({"provider-id": source.provider, "cred": {"pool": source.pool}}),
        )
    }
    fn log_warn(&self, message: &str) {
        zenpie_plugin::guest::host::log(3, message);
    }
}

#[cfg(target_arch = "wasm32")]
fn wasm_select(args: Value) -> Option<Value> {
    use zenpie_plugins_kit::wasm::settings;
    let cfg = settings("default");
    let augmented = auto::augment_settings(&cfg, &args["route-ctx"], &WasmEnv);
    let cfg = augmented.as_ref().unwrap_or(&cfg);
    result(Ok(router_shared::wasm_host::select_cas(
        cfg,
        &args["route-ctx"],
        ROUTER_STATE_KEY,
        &WasmEnv,
    )))
}

#[cfg(target_arch = "wasm32")]
fn wasm_on_outcome(args: Value) -> Option<Value> {
    router_shared::wasm_host::record_outcome_cas(ROUTER_STATE_KEY, &args, &WasmEnv);
    None
}

#[cfg(target_arch = "wasm32")]
fn wasm_describe(args: Value) -> Option<Value> {
    use zenpie_plugins_kit::wasm::settings;
    let cfg = settings("default");
    let now_ms = args.get("now_ms").and_then(Value::as_u64).unwrap_or(0);
    let augmented = auto::augment_settings(&cfg, &describe_route_ctx(now_ms), &WasmEnv);
    let cfg = augmented.as_ref().unwrap_or(&cfg);
    result(Ok(router_shared::wasm_host::describe_with_live_status(
        cfg,
        ROUTER_STATE_KEY,
        now_ms,
        &WasmEnv,
    )))
}

fn wasm_invoke_action(args: Value) -> Option<Value> {
    result(router_shared::invoke_action(&args))
}

#[cfg(not(target_arch = "wasm32"))]
fn wasm_select(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn wasm_on_outcome(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn wasm_describe(_: Value) -> Option<Value> {
    None
}

#[cfg(test)]
mod tests;
