# 文件模板

优先运行 `cargo xtask new <provider|agent|middleware|observer|tools> <name>` 自动生成文件。
以下以 `provider-foo`（目录 `providers/foo/`）为例展示标准骨架；其它槽位替换 slot / cardinality / 导出即可。

## plugin.toml

```toml
schema_version = 1
id = "provider-foo"
name = "Foo"
version = "0.0.1"
abi_version = "1.0"
decl_version = "1.0"
min_host_version = "0.0.1"
kind = "wasm"
activation = "lazy"
repository = "https://github.com/ZenAppDev/zenpie-plugins"
license = "MIT"
description = "Multi-instance provider for Foo API with KeyPool scheduling."

[[modules]]
slot = "provider"
name = "default"
cardinality = "multi"

[ui]
# 多例插件：聚合进固定工作区，不挂侧边栏
nav_slot = "none"
layout = "form_settings"
label = "Foo"
icon = "icon.svg"

[capabilities]
http_allow_hosts = ["api.foo.example"]
allow_private_network = false
use_slots = []
storage = false
agent_paths = []
probe_binaries = []
```

## Cargo.toml

```toml
[package]
name = "provider-foo"
description = "ZenPie provider 插件：Foo"
version.workspace = true
edition.workspace = true
license.workspace = true
publish.workspace = true

[lib]
crate-type = ["cdylib", "rlib"]

[dependencies]
serde_json.workspace = true
zenpie-plugin.workspace = true
zenpie-plugins-kit.workspace = true

[dev-dependencies]
zenpie-decl.workspace = true
zenpie-plugins-test-support.workspace = true
tokio = { workspace = true, features = ["macros", "rt"] }

[lints]
workspace = true
```

> crate 的 `version` 跟随 workspace，插件版本只看 `plugin.toml` 的 `version`。

## src/lib.rs 骨架

```rust
//! `provider-foo`：Foo 模型供应商（`provider` 多例槽位）。
//!
//! 设置（模块 `default`）：
//!
//! ```json
//! {"base_url": "https://api.foo.example"}
//! ```

use serde_json::{Value, json};
use zenpie_plugin::{PluginError, result};

/// 设置页声明（纯函数，含 `zenpie-decl 1.1` `config_schema` / `status`）。
pub fn describe(settings: &Value) -> Value {
    let base = settings
        .get("base_url")
        .and_then(Value::as_str)
        .unwrap_or("https://api.foo.example");
    json!({
        "layout": "form_settings",
        "nodes": [
            {"type": "key_value", "label": "地址", "value": base}
        ],
        "config_schema": {
            "title": "Foo Credentials",
            "module": "default",
            "fields": [
                {
                    "key": "api_key",
                    "label": "API Key",
                    "kind": { "type": "secret", "pool": "foo" }
                }
            ]
        },
        "status": {
            "summary": format!("Foo · {base}"),
            "tone": "ok",
            "items": [
                { "label": "Endpoint", "value": base, "tone": "ok", "mono": true }
            ],
            "notices": []
        }
    })
}

zenpie_plugin::abi_section!("provider-plugin");
zenpie_plugin::export!("provider", "list-providers", list_providers);
zenpie_plugin::export!("provider", "authorize", unsupported);
zenpie_plugin::export!("provider", "finish", unsupported);
zenpie_plugin::export!("provider", "refresh", unsupported);
zenpie_plugin::export!("provider", "models", models);
zenpie_plugin::export!("provider", "call", call);
zenpie_plugin::export!("provider", "quota", unsupported);
zenpie_plugin::export!("ui-decl", "describe", ui_describe);
zenpie_plugin::export!("ui-decl", "render-view", ui_describe);
zenpie_plugin::export!("ui-decl", "invoke-action", unsupported);

fn unsupported(_: Value) -> Option<Value> {
    result(Err(PluginError::unsupported("provider-foo 不支持该操作")))
}

#[cfg(target_arch = "wasm32")]
mod wasm {
    use super::*;
    use zenpie_plugin::guest::host;
    use zenpie_plugins_kit::{str_of, wasm::settings};

    pub fn list_providers(_: Value) -> Option<Value> {
        result(Ok(
            json!([{"id": "foo", "kind": "openai", "protocols": ["openai"], "auth": ["api_key"]}]),
        ))
    }

    pub fn models(args: Value) -> Option<Value> {
        let _ = str_of(&args, "provider-id");
        // ... keypool_acquire → http_json → keypool_report
        result(Ok(json!([])))
    }

    pub fn call(args: Value) -> Option<Value> {
        let outcome = (|| {
            let _req = &args["req"];
            // ... 组装上游请求，body 句柄直通
            host::http_send(&json!({}))
        })();
        result(outcome)
    }

    pub fn ui_describe(_: Value) -> Option<Value> {
        result(Ok(describe(&settings("default"))))
    }
}

#[cfg(target_arch = "wasm32")]
use wasm::{call, list_providers, models, ui_describe};

#[cfg(not(target_arch = "wasm32"))]
fn list_providers(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn models(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn call(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn ui_describe(_: Value) -> Option<Value> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use zenpie_decl::{PluginUiDescribe, validate_config_schema, validate_status_view};

    #[test]
    fn describe_validates_against_decl_schema() {
        let ui: PluginUiDescribe = serde_json::from_value(describe(&json!({}))).expect("decl");
        validate_config_schema(ui.config_schema.as_ref().expect("schema")).expect("schema");
        validate_status_view(ui.status.as_ref().expect("status")).expect("status");
    }
}
```

> 本骨架符合 `cargo xtask lint-gate`（无 `mod.rs`、无 `#[allow(...)]`、无 `dead_code`）。`models` / `call` 中的 `// ...` 处需替换为真实逻辑。
> 若编写 ABI `1.1` 插件（如 `protocol` 槽位），将 `abi_section!` / `export!` / `guest::host` 替换为 `abi_section_1_1!` / `export_1_1!` / `guest::v1_1::host`，并将 `plugin.toml` 的 `abi_version` 设为 `"1.1"`、`min_host_version` 设为 `"0.0.1"`。

## icon.svg

```svg
<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round">
  <circle cx="12" cy="12" r="8"/>
  <path d="M8 12h8"/>
</svg>
```

## README.md 提纲

```markdown
# Foo (`provider-foo`)

Official ZenPie `provider` plugin for Foo (`slot = "provider"`, `cardinality = "multi"`, `activation = "lazy"`).

## Capabilities        —— 导出了哪些函数、支持的协议 / 鉴权方式
## Configuration       —— 模块 `default` 的设置 JSON 示例
## Capabilities & Safety —— 逐项解释 [capabilities] 为何需要（主机白名单、存储等）
```
