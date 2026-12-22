//! `router-core`：ZenPie 默认独占路由插件（`router` 槽位）。
//!
//! 选路、协议分层、熔断与连续会话保持的实现在 `router-shared`；本 crate 只做 wasm 导出与
//! 宿主环境绑定。`router-auto` 复用同一实现并额外提供自动组合，二者独立导出 ABI 符号。

pub use router_shared::*;

use serde_json::Value;
use zenpie_plugin::result;

#[cfg(target_arch = "wasm32")]
use router_shared::wasm_host::WasmEnv;

#[cfg(target_arch = "wasm32")]
const ROUTER_STATE_KEY: &str = "mem.router.state";

zenpie_plugin::abi_section!("router-plugin");
zenpie_plugin::export!("router", "select-candidates", wasm_select);
zenpie_plugin::export!("router", "on-outcome", wasm_on_outcome);
zenpie_plugin::export!("ui-decl", "describe", wasm_describe);
zenpie_plugin::export!("ui-decl", "render-view", wasm_describe);
zenpie_plugin::export!("ui-decl", "invoke-action", wasm_invoke_action);

#[cfg(target_arch = "wasm32")]
fn wasm_select(args: Value) -> Option<Value> {
    use zenpie_plugins_kit::wasm::settings;
    let cfg = settings("default");
    result(Ok(router_shared::wasm_host::select_cas(
        &cfg,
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
    result(Ok(router_shared::wasm_host::describe_with_live_status(
        &cfg,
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
