//! `cargo xtask new <slot> <id>` 插件脚手架生成器。
//!
//! 支持多例槽位：`provider`、`agent`、`middleware`、`observer`、`tools`（通用工具与可反射 MCP 工具槽位），
//! 生成的模板默认对齐创世 `0.0.1`、`zenpie-decl 1.1`、`[lints] workspace = true`、零 `mod.rs`、零 `#[allow]`。

use std::path::Path;

/// 生成新插件脚手架目录与基础文件。
pub fn create_plugin(root: &Path, args: &[String]) -> Result<(), String> {
    let (slot, id, declarative) = match args {
        [s, i] => (s.as_str(), i.as_str(), false),
        [s, i, flag] if flag == "--declarative" => (s.as_str(), i.as_str(), true),
        _ => {
            return Err(
                "用法：cargo xtask new <provider|agent|middleware|observer|tools> <plugin-id> [--declarative]"
                    .into(),
            );
        }
    };
    validate_plugin_id(id)?;

    let (category, slug) = match slot {
        "provider" => ("providers", id.strip_prefix("provider-").unwrap_or(id)),
        "agent" => ("agents", id.strip_prefix("agent-").unwrap_or(id)),
        "middleware" => ("middleware", id.strip_prefix("middleware-").unwrap_or(id)),
        "observer" => ("observers", id.strip_prefix("observer-").unwrap_or(id)),
        "tools" => ("tools", id.strip_prefix("tools-").unwrap_or(id)),
        other => {
            return Err(format!(
                "不支持的槽位 `{other}`（支持：provider、agent、middleware、observer、tools）"
            ));
        }
    };
    if slug.is_empty() {
        return Err(format!("插件 ID `{id}` 缺少具体名称后缀"));
    }
    if declarative && !matches!(slot, "provider" | "agent") {
        return Err(format!(
            "`--declarative` 仅支持 provider 和 agent 槽位，不支持 `{slot}`"
        ));
    }

    let rel_dir = format!("{category}/{slug}");
    let dir = root.join(&rel_dir);
    if dir.exists() {
        return Err(format!("目录已存在：{rel_dir}"));
    }

    let display_name = title_case(slug);
    if declarative {
        let assets_dir = dir.join("assets");
        std::fs::create_dir_all(&assets_dir)
            .map_err(|e| format!("创建目录 {} 失败：{e}", assets_dir.display()))?;
        std::fs::write(
            dir.join("plugin.toml"),
            render_declarative_manifest(slot, id, slug, &display_name),
        )
        .map_err(|e| format!("写入 plugin.toml 失败：{e}"))?;
        std::fs::write(
            assets_dir.join("spec.json"),
            render_declarative_spec(slot, id, slug, &display_name),
        )
        .map_err(|e| format!("写入 assets/spec.json 失败：{e}"))?;
        std::fs::write(dir.join("icon.svg"), render_icon_svg(&display_name))
            .map_err(|e| format!("写入 icon.svg 失败：{e}"))?;
        std::fs::write(
            dir.join("README.md"),
            render_readme(slot, id, &display_name),
        )
        .map_err(|e| format!("写入 README.md 失败：{e}"))?;
        println!("created declarative {rel_dir} ({id}, slot={slot})");
        println!("该插件复用共享运行时，无需修改根目录 Cargo.toml");
        return Ok(());
    }

    let src_dir = dir.join("src");
    std::fs::create_dir_all(&src_dir)
        .map_err(|e| format!("创建目录 {} 失败：{e}", src_dir.display()))?;

    std::fs::write(
        dir.join("plugin.toml"),
        render_manifest(slot, id, &display_name),
    )
    .map_err(|e| format!("写入 plugin.toml 失败：{e}"))?;
    std::fs::write(
        dir.join("Cargo.toml"),
        render_cargo_toml(slot, id, &display_name),
    )
    .map_err(|e| format!("写入 Cargo.toml 失败：{e}"))?;
    std::fs::write(
        src_dir.join("lib.rs"),
        render_lib_rs(slot, id, &display_name),
    )
    .map_err(|e| format!("写入 src/lib.rs 失败：{e}"))?;
    std::fs::write(dir.join("icon.svg"), render_icon_svg(&display_name))
        .map_err(|e| format!("写入 icon.svg 失败：{e}"))?;
    std::fs::write(
        dir.join("README.md"),
        render_readme(slot, id, &display_name),
    )
    .map_err(|e| format!("写入 README.md 失败：{e}"))?;

    println!("created {rel_dir} ({id}, slot={slot})");
    println!("下一步：将 \"{rel_dir}\" 加入根目录 Cargo.toml 的 [workspace].members");
    if slot == "tools" {
        println!(
            "注意：若无需向 /mcp 反射工具，可让 `tools::discover-tools` 返回 `{{\"tools\": []}}` 仅通过 `ui-decl` 提供能力。"
        );
    }
    Ok(())
}

fn validate_plugin_id(id: &str) -> Result<(), String> {
    let bytes = id.as_bytes();
    let valid = (2..=63).contains(&bytes.len())
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-');
    if valid {
        Ok(())
    } else {
        Err(format!(
            "插件 ID `{id}` 不合法：只允许小写字母、数字和连字符，长度 2–63 且以字母或数字开头"
        ))
    }
}

fn title_case(slug: &str) -> String {
    slug.split('-')
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn render_manifest(slot: &str, id: &str, display_name: &str) -> String {
    let layout = match slot {
        "agent" => "grid_cards",
        _ => "form_settings",
    };
    let storage = matches!(slot, "middleware" | "observer" | "tools");
    let capabilities_block = if storage {
        "\n[capabilities]\nstorage = true\n"
    } else {
        ""
    };
    let timeout = if slot == "provider" {
        "\n[limits]\ncall_timeout_ms = 600000\n"
    } else {
        ""
    };
    format!(
        r#"schema_version = 1
id = "{id}"
name = "{display_name}"
version = "0.0.1"
abi_version = "1.0"
decl_version = "1.0"
min_host_version = "0.0.6"
kind = "wasm"
activation = "lazy"
repository = "https://github.com/ZenAppDev/zenpie-plugins"
license = "MIT"
description = "{display_name} official ZenPie {slot} plugin."

[[modules]]
slot = "{slot}"
name = "default"
cardinality = "multi"

[ui]
nav_slot = "none"
layout = "{layout}"
label = "{display_name}"
icon = "icon.svg"
{capabilities_block}{timeout}"#
    )
}

pub fn render_cargo_toml(slot: &str, id: &str, display_name: &str) -> String {
    format!(
        r#"[package]
name = "{id}"
description = "ZenPie {slot} 插件：{display_name}"
version.workspace = true
edition.workspace = true
license.workspace = true
publish.workspace = true

[lib]
crate-type = ["cdylib", "rlib"]

[dependencies]
serde_json.workspace = true
zenpie-decl.workspace = true
zenpie-plugin.workspace = true
zenpie-plugins-kit.workspace = true

[lints]
workspace = true
"#
    )
}

pub fn render_lib_rs(slot: &str, id: &str, display_name: &str) -> String {
    match slot {
        "observer" => format!(
            r#"//! `{id}`：ZenPie 观察者插件骨架（`observer` 多例槽位）。

use serde_json::{{Value, json}};
use zenpie_decl::{{ConfigSchema, PluginUiDescribe, StatusItem, StatusTone, StatusView}};
use zenpie_plugin::{{PluginError, result}};

pub fn describe_ui() -> PluginUiDescribe {{
    PluginUiDescribe {{
        config_schema: Some(ConfigSchema {{
            title: Some("{display_name}".into()),
            description: Some("Configure {display_name} observer settings.".into()),
            module: Some("default".into()),
            ..ConfigSchema::default()
        }}),
        status: Some(StatusView {{
            summary: Some("{display_name} ready".into()),
            tone: StatusTone::Ok,
            items: vec![StatusItem {{
                label: "Plugin".into(),
                value: "{id}".into(),
                tone: StatusTone::Neutral,
                mono: true,
            }}],
            notices: Vec::new(),
        }}),
        ..PluginUiDescribe::default()
    }}
}}

zenpie_plugin::abi_section!("observer-plugin");
zenpie_plugin::export!("observer", "on-event", on_event);
zenpie_plugin::export!("observer", "flush", flush);
zenpie_plugin::export!("ui-decl", "describe", ui_describe);
zenpie_plugin::export!("ui-decl", "render-view", ui_describe);
zenpie_plugin::export!("ui-decl", "invoke-action", invoke_action);

fn on_event(_args: Value) -> Option<Value> {{
    result(Ok(Value::Null))
}}

fn flush(_args: Value) -> Option<Value> {{
    result(Ok(Value::Null))
}}

fn ui_describe(_args: Value) -> Option<Value> {{
    result(serde_json::to_value(describe_ui()).map_err(|e| PluginError::internal(e.to_string())))
}}

fn invoke_action(_args: Value) -> Option<Value> {{
    result(Ok(json!({{"ok": true}})))
}}
"#
        ),
        "middleware" => format!(
            r#"//! `{id}`：ZenPie 中间件插件骨架（`middleware` 多例槽位）。

use serde_json::{{Value, json}};
use zenpie_decl::{{ConfigSchema, PluginUiDescribe, StatusTone, StatusView}};
use zenpie_plugin::{{PluginError, result}};

pub fn describe_ui() -> PluginUiDescribe {{
    PluginUiDescribe {{
        config_schema: Some(ConfigSchema {{
            title: Some("{display_name}".into()),
            module: Some("default".into()),
            ..ConfigSchema::default()
        }}),
        status: Some(StatusView {{
            summary: Some("{display_name} active".into()),
            tone: StatusTone::Ok,
            ..StatusView::default()
        }}),
        ..PluginUiDescribe::default()
    }}
}}

zenpie_plugin::abi_section!("middleware-plugin");
zenpie_plugin::export!("middleware", "on-request", on_request);
zenpie_plugin::export!("middleware", "on-response", on_response);
zenpie_plugin::export!("ui-decl", "describe", ui_describe);
zenpie_plugin::export!("ui-decl", "render-view", ui_describe);
zenpie_plugin::export!("ui-decl", "invoke-action", invoke_action);

fn on_request(_args: Value) -> Option<Value> {{
    result(Ok(json!({{"req": null, "short-circuit": null, "meta": null}})))
}}

fn on_response(args: Value) -> Option<Value> {{
    result(Ok(args["resp"].clone()))
}}

fn ui_describe(_args: Value) -> Option<Value> {{
    result(serde_json::to_value(describe_ui()).map_err(|e| PluginError::internal(e.to_string())))
}}

fn invoke_action(_args: Value) -> Option<Value> {{
    result(Err(PluginError::unsupported("no actions configured")))
}}
"#
        ),
        "agent" => {
            let slug = id.strip_prefix("agent-").unwrap_or(id);
            format!(
                r#"//! `{id}`：ZenPie Agent 适配器插件骨架（`agent` 多例槽位，Plan-Only）。

use zenpie_plugins_kit::agent::{{Profile, Scope}};

/// {display_name} 接入描述。
pub static PROFILE: Profile = Profile {{
    plugin_id: "{id}",
    agent_id: "{slug}",
    label: "{display_name}",
    short_label: Some("{display_name}"),
    aliases: &[],
    binary: "{slug}",
    global: Scope {{
        structured: &[],
        rules: None,
        skills: None,
    }},
    workspace: None,
    progressive_skills: true,
    ..Profile::DEFAULTS
}};

zenpie_plugins_kit::agent_plugin!(PROFILE);
"#
            )
        }
        "tools" => format!(
            r#"//! `{id}`：ZenPie 通用工具插件骨架（`tools` 多例槽位，可按需反射为 MCP 工具或通过 `ui-decl` 提供后台能力）。

use serde_json::{{Value, json}};
use zenpie_decl::{{ActionSpec, ActionStyle, ConfigSchema, PluginUiDescribe, StatusTone, StatusView}};
use zenpie_plugin::{{PluginError, result}};
use zenpie_plugins_kit::{{action_call, str_of}};

pub fn describe_ui() -> PluginUiDescribe {{
    PluginUiDescribe {{
        config_schema: Some(ConfigSchema {{
            title: Some("{display_name}".into()),
            description: Some("Standalone utility tool plugin.".into()),
            module: Some("default".into()),
            ..ConfigSchema::default()
        }}),
        actions: vec![ActionSpec {{
            id: "run".into(),
            label: "Run Tool".into(),
            style: ActionStyle::Primary,
            ..ActionSpec::default()
        }}],
        status: Some(StatusView {{
            summary: Some("{display_name} ready".into()),
            tone: StatusTone::Neutral,
            ..StatusView::default()
        }}),
        ..PluginUiDescribe::default()
    }}
}}

zenpie_plugin::abi_section!("tools-plugin");
zenpie_plugin::export!("tools", "discover-tools", discover_tools);
zenpie_plugin::export!("tools", "load-tool-schema", load_tool_schema);
zenpie_plugin::export!("tools", "call-tool", call_tool);
zenpie_plugin::export!("ui-decl", "describe", ui_describe);
zenpie_plugin::export!("ui-decl", "render-view", ui_describe);
zenpie_plugin::export!("ui-decl", "invoke-action", invoke_action);

fn discover_tools(_args: Value) -> Option<Value> {{
    result(Ok(json!({{"tools": []}})))
}}

fn load_tool_schema(args: Value) -> Option<Value> {{
    let tool = str_of(&args, "tool").trim();
    result(Err(PluginError::unsupported(format!("{id} does not expose MCP tool `{{tool}}`"))))
}}

fn call_tool(args: Value) -> Option<Value> {{
    let tool = str_of(&args, "tool").trim();
    result(Err(PluginError::unsupported(format!("{id} does not expose MCP tool `{{tool}}`"))))
}}

fn ui_describe(_args: Value) -> Option<Value> {{
    result(serde_json::to_value(describe_ui()).map_err(|e| PluginError::internal(e.to_string())))
}}

fn invoke_action(args: Value) -> Option<Value> {{
    let (_call, action) = action_call(&args);
    match action {{
        "run" => result(Ok(json!({{"ok": true, "message": "{display_name} completed"}}))),
        other => result(Err(PluginError::invalid_input(format!("unknown action: {{other}}")))),
    }}
}}
"#
        ),
        _ => format!(
            r#"//! `{id}`：ZenPie 供应商插件骨架（`provider` 多例槽位）。

use serde_json::{{Value, json}};
use zenpie_decl::{{ConfigSchema, FieldKind, FieldSpec, PluginUiDescribe, StatusTone, StatusView}};
use zenpie_plugin::{{PluginError, result}};

pub fn describe_ui() -> PluginUiDescribe {{
    PluginUiDescribe {{
        config_schema: Some(ConfigSchema {{
            title: Some("{display_name}".into()),
            module: Some("default".into()),
            fields: vec![FieldSpec {{
                key: "api_key".into(),
                label: "API Key".into(),
                kind: FieldKind::Secret {{
                    pool: "{id}".into(),
                }},
                ..FieldSpec::default()
            }}],
            ..ConfigSchema::default()
        }}),
        status: Some(StatusView {{
            summary: Some("{display_name} provider ready".into()),
            tone: StatusTone::Ok,
            ..StatusView::default()
        }}),
        ..PluginUiDescribe::default()
    }}
}}

zenpie_plugin::abi_section!("provider-plugin");
zenpie_plugin::export!("provider", "list-providers", list_providers);
zenpie_plugin::export!("provider", "authorize", unsupported);
zenpie_plugin::export!("provider", "finish", unsupported);
zenpie_plugin::export!("provider", "refresh", unsupported);
zenpie_plugin::export!("provider", "models", unsupported);
zenpie_plugin::export!("provider", "call", unsupported);
zenpie_plugin::export!("provider", "quota", unsupported);
zenpie_plugin::export!("ui-decl", "describe", ui_describe);
zenpie_plugin::export!("ui-decl", "render-view", ui_describe);
zenpie_plugin::export!("ui-decl", "invoke-action", unsupported);

fn list_providers(_args: Value) -> Option<Value> {{
    result(Ok(json!([{{
        "id": "{id}",
        "name": "{display_name}",
        "kind": "openai_compatible",
        "protocols": ["openai"],
        "auth": ["api_key"],
    }}])))
}}

fn ui_describe(_args: Value) -> Option<Value> {{
    result(serde_json::to_value(describe_ui()).map_err(|e| PluginError::internal(e.to_string())))
}}

fn unsupported(_args: Value) -> Option<Value> {{
    result(Err(PluginError::unsupported("not implemented yet")))
}}
"#
        ),
    }
}

pub fn render_icon_svg(display_name: &str) -> String {
    let initial = display_name
        .chars()
        .find(|c| c.is_ascii_alphanumeric())
        .unwrap_or('Z')
        .to_ascii_uppercase();
    format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none">
  <rect x="2" y="2" width="20" height="20" rx="5" fill="#18181B"/>
  <text x="12" y="16" text-anchor="middle" font-family="system-ui, sans-serif" font-size="12" font-weight="600" fill="#FAFAFA">{initial}</text>
</svg>
"##
    )
}

pub fn render_declarative_manifest(slot: &str, id: &str, slug: &str, display_name: &str) -> String {
    match slot {
        "agent" => format!(
            r#"schema_version = 1
id = "{id}"
name = "{display_name}"
version = "0.0.1"
abi_version = "1.0"
decl_version = "1.0"
min_host_version = "0.2.4"
kind = "wasm"
activation = "lazy"
repository = "https://github.com/ZenAppDev/zenpie-plugins"
license = "MIT"
description = "{display_name} official ZenPie agent plugin."

[[modules]]
slot = "agent"
name = "{slug}"
cardinality = "multi"

[ui]
nav_slot = "none"
layout = "grid_cards"
label = "{display_name}"
icon = "icon.svg"

[capabilities]
agent_paths = [
  "~/.{slug}/mcp.json",
  "~/.{slug}/rules/zenpie.md",
  "~/.{slug}/skills/**",
]
probe_binaries = ["{slug}"]
"#
        ),
        _ => format!(
            r#"schema_version = 1
id = "{id}"
name = "{display_name}"
version = "0.0.1"
abi_version = "1.0"
decl_version = "1.0"
min_host_version = "0.2.4"
kind = "wasm"
activation = "lazy"
repository = "https://github.com/ZenAppDev/zenpie-plugins"
license = "MIT"
description = "{display_name} official ZenPie provider plugin."

[[modules]]
slot = "provider"
name = "default"
cardinality = "multi"

[ui]
nav_slot = "none"
layout = "form_settings"
label = "{display_name}"
icon = "icon.svg"

[capabilities]
http_allow_hosts = ["api.example.com"]

[limits]
call_timeout_ms = 600000
"#
        ),
    }
}

pub fn render_declarative_spec(slot: &str, id: &str, slug: &str, display_name: &str) -> String {
    let val = match slot {
        "agent" => serde_json::json!({
            "runtime": "profile-agent",
            "plugin_id": id,
            "agent_id": slug,
            "label": display_name,
            "short_label": display_name,
            "aliases": [],
            "binary": slug,
            "global": {
                "structured": [{
                    "path": format!("~/.{slug}/mcp.json"),
                    "format": "jsonc",
                    "owned": [["mcpServers", "zenpie"]],
                    "preset": "http_mcp_server"
                }],
                "rules": format!("~/.{slug}/rules/zenpie.md"),
                "skills": format!("~/.{slug}/skills")
            },
            "progressive_skills": true,
            "model_support": "manual"
        }),
        _ => serde_json::json!({
            "runtime": "simple-provider",
            "id": slug,
            "plugin_id": id,
            "display_name": display_name,
            "brand_label": display_name,
            "short_label": display_name,
            "api_host": "api.example.com",
            "api_base": "https://api.example.com/v1",
            "models_url": "https://api.example.com/v1/models",
            "console_url": "https://example.com/keys",
            "key_label": format!("{display_name} API 密钥"),
            "key_description": format!("填写你的 {display_name} API 密钥。"),
            "key_placeholder": "sk-...",
            "allowlist_group": "可选设置",
            "allowlist_description": "可选：仅展示列表中的模型。",
            "test_description": format!("使用已保存的 API 密钥请求 {display_name} 模型列表。"),
            "models_error_prefix": format!("获取 {display_name} 模型列表失败"),
            "status_summary": format!("{display_name} 已就绪"),
            "protocols": ["openai"],
            "table_title": format!("{display_name} 接口与上游地址"),
            "table_columns": ["网关路径", "格式", "上游地址"],
            "table_rows": [
                ["/v1/chat/completions", "openai", "https://api.example.com/v1/chat/completions"]
            ],
            "api_key_only_msg": format!("{display_name} 仅支持通过 API 密钥接入，请在设置页中配置密钥"),
            "quota_unsupported_msg": format!("{display_name} 暂不提供统一余额查询接口"),
            "auth_mode": "bearer",
            "routes": [
                ["/v1/chat/completions", "https://api.example.com/v1/chat/completions"]
            ]
        }),
    };
    format!(
        "{}\n",
        serde_json::to_string_pretty(&val).unwrap_or_default()
    )
}

pub fn render_readme(slot: &str, id: &str, display_name: &str) -> String {
    format!(
        r#"# {display_name} (`{id}`)

Official ZenPie `{slot}` plugin.

## Installation

Install from **Plugin Marketplace** in ZenPie Desktop or via CLI:

```bash
zenpie plugins install {id}
```
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scaffold_templates_pass_rust_gate_and_parse_manifests() {
        for (slot, id) in [
            ("provider", "provider-demo"),
            ("agent", "agent-demo"),
            ("middleware", "middleware-demo"),
            ("observer", "observer-demo"),
            ("tools", "tools-demo"),
        ] {
            let manifest = render_manifest(slot, id, "Demo");
            assert!(manifest.contains("version = \"0.0.1\""));
            assert!(manifest.contains("min_host_version = \"0.0.6\""));
            assert!(manifest.contains("license = \"MIT\""));
            assert!(!manifest.contains("http_allow_hosts = []"));
            let parsed = zenpie_host::Manifest::parse(&manifest).expect("parse manifest");
            parsed
                .validate(&zenpie_host::HostPolicy::default())
                .expect("validate manifest");
            let lib = render_lib_rs(slot, id, "Demo");
            if slot == "tools" {
                assert!(lib.contains("discover-tools"));
                assert!(lib.contains("load-tool-schema"));
                assert!(lib.contains("call-tool"));
            }
            let mut violations = Vec::new();
            crate::lint_gate::check_rust_source("src/lib.rs", &lib, &mut violations);
            assert!(violations.is_empty(), "{slot}: {violations:?}");
        }
    }
}
