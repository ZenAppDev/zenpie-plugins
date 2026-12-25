//! Wasm runtime binding for [`RegistryIo`].

use serde_json::Value;
use zenpie_plugin::PluginError;
use zenpie_plugin::guest::host;
use zenpie_plugins_kit::{key_outcome, retry_after_ms};

use crate::net::Store;
use crate::net::wasm::{DirStore, http_follow};

use super::*;

struct WasmRegistryIo {
    store: DirStore,
}

impl RegistryIo for WasmRegistryIo {
    fn store(&self) -> &dyn Store {
        &self.store
    }

    fn http_get(&self, url: &str, headers: Vec<Value>) -> Result<(u16, Value, Vec<u8>), String> {
        http_follow("GET", url, headers, None, 15_000, 2).map_err(|e| e.message)
    }

    fn acquire_optional_key(&self, pool: &str) -> OptionalKey {
        match host::keypool_acquire(pool) {
            Ok((key_id, secret)) => OptionalKey::Leased { key_id, secret },
            Err(e) if e.code == "invalid-input" => OptionalKey::Unconfigured,
            Err(e) => OptionalKey::Unavailable(e.message),
        }
    }

    fn report_key(&self, pool: &str, key_id: &str, status: u16, resp_headers: &Value) {
        let (outcome, retry_after) = key_outcome(status, retry_after_ms(resp_headers));
        host::keypool_report(pool, key_id, outcome, retry_after);
    }
}

impl WasmRegistryIo {
    fn is_pool_configured(&self, pool: &str) -> bool {
        match host::keypool_acquire(pool) {
            Ok((key_id, _)) => {
                host::keypool_report(pool, &key_id, "ok", None);
                true
            }
            Err(e) => e.code != "invalid-input",
        }
    }
}

/// Handle `invoke-action("registry-sources")`.
pub fn sources_info() -> Result<Value, PluginError> {
    let io = WasmRegistryIo { store: DirStore };
    Ok(sources_json(
        io.is_pool_configured(GLAMA_KEYPOOL),
        io.is_pool_configured(SMITHERY_KEYPOOL),
    ))
}

/// Handle `invoke-action("registry-search")`.
pub fn search(args: &Value) -> Result<Value, PluginError> {
    let io = WasmRegistryIo { store: DirStore };
    execute_search(&io, args)
        .map(|p| p.to_json())
        .map_err(PluginError::internal)
}

/// Handle `invoke-action("registry-preview")`.
pub fn preview(args: &Value) -> Result<Value, PluginError> {
    let io = WasmRegistryIo { store: DirStore };
    execute_preview(&io, args)
        .map(|p| p.to_json())
        .map_err(PluginError::internal)
}
