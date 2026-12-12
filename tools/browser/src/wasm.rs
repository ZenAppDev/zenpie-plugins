//! Wasm 运行期绑定（ABI `1.2`）：`tools`（`discover-tools` / `load-tool-schema` / `call-tool`）与 `ui-decl`。

use serde_json::{Value, json};
use zenpie_plugin::guest::v1_2::host;
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::str_of;

use crate::engine::{BrowserIo, execute_browser_tool};
use crate::ui::{describe_ui_live, execute_ui_action};
use crate::{BROWSER_TOOL, discover_tools_response, tool_descriptor};

struct WasmBrowserIo;

impl BrowserIo for WasmBrowserIo {
    fn browser_list(&self, scope: &Value) -> Result<Value, String> {
        host::browser_list(scope).map_err(|e| format!("[{}] {}", e.code, e.message))
    }

    fn browser_call(
        &self,
        conn_id: &str,
        payload: &Value,
        timeout_ms: u32,
    ) -> Result<Value, String> {
        host::browser_call(conn_id, payload, timeout_ms)
            .map_err(|e| format!("[{}] {}", e.code, e.message))
    }

    fn browser_ext_control(&self, cmd: &Value) -> Result<Value, String> {
        host::browser_ext_control(cmd).map_err(|e| format!("[{}] {}", e.code, e.message))
    }

    fn storage_read(&self, key: &str) -> Option<Vec<u8>> {
        host::storage_read(key).ok().flatten()
    }

    fn storage_write(&self, key: &str, data: &[u8]) -> Result<(), String> {
        host::storage_write(key, data).map_err(|e| format!("[{}] {}", e.code, e.message))
    }

    fn storage_delete(&self, key: &str) {
        let _ = host::storage_delete(key);
    }
}

fn default_settings() -> Value {
    host::settings("default", None).unwrap_or_else(|_| json!({}))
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
    if tool != BROWSER_TOOL {
        return result(Err(PluginError::invalid_input(format!(
            "tools-browser 未知工具 `{tool}`"
        ))));
    }
    let arguments = args.get("arguments").unwrap_or(&Value::Null);
    let ctx = args.get("ctx").unwrap_or(&Value::Null);
    let settings = default_settings();
    let io = WasmBrowserIo;
    result(Ok(execute_browser_tool(&io, arguments, ctx, &settings)))
}

pub fn ui_describe(_args: Value) -> Option<Value> {
    let io = WasmBrowserIo;
    let desc = describe_ui_live(&io, &default_settings());
    result(serde_json::to_value(desc).map_err(|e| PluginError::internal(e.to_string())))
}

pub fn invoke_action(args: Value) -> Option<Value> {
    let call = args.get("call").unwrap_or(&args);
    let io = WasmBrowserIo;
    let settings = default_settings();
    match execute_ui_action(&io, call, &settings) {
        Ok(v) => result(Ok(v)),
        Err(msg) => {
            if msg.contains("不支持界面动作") {
                result(Err(PluginError::unsupported(msg)))
            } else {
                result(Err(PluginError::internal(msg)))
            }
        }
    }
}
