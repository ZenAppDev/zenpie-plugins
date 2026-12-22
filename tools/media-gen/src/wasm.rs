//! Wasm 运行期绑定：`tools`（`discover-tools` / `load-tool-schema` / `call-tool`）与 `ui-decl`。

use serde_json::Value;
use zenpie_plugin::guest::host;
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::wasm::settings;
use zenpie_plugins_kit::{action_call, str_of};

use crate::{
    GENERATE_IMAGE, GENERATE_VIDEO, GENERATION_RESULT, MediaIo, describe_ui,
    discover_tools_response, execute_generate_image, execute_generate_video,
    execute_generation_result, tool_descriptor,
};

struct WasmMediaIo;

impl MediaIo for WasmMediaIo {
    fn invoke_provider(&self, provider_plugin_id: &str, payload: &Value) -> Result<Value, String> {
        let target = format!("provider:{provider_plugin_id}");
        host::bus_invoke(&target, "call", payload)
            .map_err(|e| format!("[{}] {}", e.code, e.message))
    }

    fn sleep_ms(&self, ms: u64) {
        host::sleep_ms(ms);
    }

    fn storage_read(&self, key: &str) -> Option<Vec<u8>> {
        host::storage_read(key).ok().flatten()
    }

    fn storage_write(&self, key: &str, data: &[u8]) {
        let _ = host::storage_write(key, data);
    }

    fn storage_delete(&self, key: &str) {
        let _ = host::storage_delete(key);
    }
}

pub fn discover_tools(args: Value) -> Option<Value> {
    let ctx = args.get("ctx").unwrap_or(&Value::Null);
    let s = settings("default");
    result(Ok(discover_tools_response(ctx, &s)))
}

pub fn load_tool_schema(args: Value) -> Option<Value> {
    let tool = str_of(&args, "tool").trim();
    let ctx = args.get("ctx").unwrap_or(&Value::Null);
    let s = settings("default");
    result(tool_descriptor(tool, ctx, &s))
}

pub fn call_tool(args: Value) -> Option<Value> {
    let tool = str_of(&args, "tool").trim();
    let arguments = args.get("arguments").unwrap_or(&Value::Null);
    let ctx = args.get("ctx").unwrap_or(&Value::Null);
    let s = settings("default");
    let io = WasmMediaIo;
    match tool {
        GENERATE_IMAGE => result(Ok(execute_generate_image(&io, arguments, ctx, &s))),
        GENERATE_VIDEO => result(Ok(execute_generate_video(&io, arguments, ctx, &s))),
        GENERATION_RESULT => result(Ok(execute_generation_result(&io, arguments, ctx))),
        other => result(Err(PluginError::invalid_input(format!(
            "tools-media-gen 未知工具 `{other}`"
        )))),
    }
}

pub fn ui_describe(_args: Value) -> Option<Value> {
    let desc = describe_ui(&settings("default"));
    result(serde_json::to_value(desc).map_err(|e| PluginError::internal(e.to_string())))
}

pub fn invoke_action(args: Value) -> Option<Value> {
    let (_call, action) = action_call(&args);
    result(Err(PluginError::unsupported(format!(
        "tools-media-gen 不支持界面动作 `{action}`"
    ))))
}
