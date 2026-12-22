//! JSON 格式 MCP 配置（`mcpServers` / `servers` / 单对象）解析与明文密钥脱敏。

use std::collections::BTreeSet;

use serde_json::Value;

use crate::is_valid_env_name;
use crate::net::clean_text;
use crate::registry::safe_header;
use crate::{cat2, cat3, cat4};

use super::cli::{is_benign_header, is_env_placeholder, strip_bearer_prefix};
use super::{
    MAX_ENV_VARS, MAX_HEADERS, MAX_TEXT_BYTES, ParsedSecret, ParsedServer, SCRUBBED_PLACEHOLDER,
    derive_label_from_command, derive_label_from_url, scrub_url_secrets, validate_mcp_endpoint_url,
    validate_stdio_args, validate_stdio_command,
};

fn scrub_server_obj(obj: &mut serde_json::Map<String, Value>) -> bool {
    let mut scrubbed = false;
    for url_key in ["url", "httpUrl", "serverUrl"] {
        if let Some(raw_url) = obj.get(url_key).and_then(Value::as_str) {
            let (clean_url, url_secrets) = scrub_url_secrets(raw_url);
            if !url_secrets.is_empty() {
                obj.insert(url_key.to_string(), Value::String(clean_url));
                scrubbed = true;
            }
        }
    }
    if let Some(env) = obj.get_mut("env").and_then(Value::as_object_mut) {
        for value in env.values_mut() {
            if let Some(s) = value.as_str()
                && !s.is_empty()
                && !is_env_placeholder(s)
                && !s.contains(SCRUBBED_PLACEHOLDER)
            {
                *value = Value::String(SCRUBBED_PLACEHOLDER.to_string());
                scrubbed = true;
            }
        }
    }
    if let Some(headers) = obj.get_mut("headers").and_then(Value::as_object_mut) {
        for (hname, hval) in headers.iter_mut() {
            if is_benign_header(&hname.trim().to_ascii_lowercase()) {
                continue;
            }
            if let Some(s) = hval.as_str() {
                let check = strip_bearer_prefix(s).unwrap_or(s.trim());
                if !check.is_empty()
                    && !is_env_placeholder(check)
                    && !s.contains(SCRUBBED_PLACEHOLDER)
                {
                    *hval = Value::String(SCRUBBED_PLACEHOLDER.to_string());
                    scrubbed = true;
                }
            }
        }
    }
    scrubbed
}

fn is_direct_server_object(obj: &serde_json::Map<String, Value>) -> bool {
    obj.get("url").and_then(Value::as_str).is_some()
        || obj.get("httpUrl").and_then(Value::as_str).is_some()
        || obj.get("serverUrl").and_then(Value::as_str).is_some()
        || obj.get("command").and_then(Value::as_str).is_some()
}

fn scrub_json_value(val: &mut Value) -> bool {
    let Some(root_obj) = val.as_object_mut() else {
        return false;
    };
    if !root_obj.contains_key("mcpServers")
        && !root_obj.contains_key("servers")
        && is_direct_server_object(root_obj)
    {
        return scrub_server_obj(root_obj);
    }
    let servers_obj = if root_obj.contains_key("mcpServers") {
        root_obj
            .get_mut("mcpServers")
            .and_then(Value::as_object_mut)
    } else if root_obj.contains_key("servers") {
        root_obj.get_mut("servers").and_then(Value::as_object_mut)
    } else {
        Some(root_obj)
    };
    let Some(map) = servers_obj else {
        return false;
    };
    let mut scrubbed = false;
    for entry in map.values_mut() {
        if let Some(obj) = entry.as_object_mut() {
            scrubbed |= scrub_server_obj(obj);
        }
    }
    scrubbed
}

fn parse_json_server_entry(
    key_hint: Option<&str>,
    obj: &serde_json::Map<String, Value>,
) -> Result<Option<ParsedServer>, String> {
    let scope = key_hint
        .map(|k| cat3("MCPs `", k, "`"))
        .unwrap_or_else(|| "MCPs 条目".to_string());
    let raw_url = obj
        .get("url")
        .or_else(|| obj.get("httpUrl"))
        .or_else(|| obj.get("serverUrl"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let command = obj
        .get("command")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if raw_url.is_some() && command.is_some() {
        return Err(cat2(&scope, " 不能同时填写 url 与 command"));
    }
    if raw_url.is_none() && command.is_none() {
        return Ok(None);
    }
    if let Some(cwd_val) = obj.get("cwd")
        && !cwd_val.is_null()
        && cwd_val.as_str().is_none_or(|s| !s.trim().is_empty())
    {
        return Err(cat2(
            &scope,
            " 暂不支持 `cwd` 字段，请在启动参数中使用绝对路径或目录参数",
        ));
    }
    if command.is_some() && obj.get("headers").is_some_and(|v| !v.is_null()) {
        return Err(cat3("stdio ", &scope, " 请使用 env，不支持 headers"));
    }

    let args = match obj.get("args") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                item.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| cat2(&scope, " 的 args 必须全是字符串"))
            })
            .collect::<Result<Vec<_>, String>>()?,
        Some(_) => return Err(cat2(&scope, " 的 args 必须是字符串数组")),
    };

    let mut env_secrets = Vec::new();
    match obj.get("env") {
        None | Some(Value::Null) => {}
        Some(Value::Object(vars)) => {
            if vars.len() > MAX_ENV_VARS {
                return Err(cat2(&scope, " 最多配置 64 个环境变量"));
            }
            let mut seen_env = BTreeSet::new();
            for (name, value) in vars {
                let env_name = name.trim();
                if !is_valid_env_name(env_name) {
                    return Err(cat4(&scope, " 的环境变量名 `", name, "` 不合法"));
                }
                if !seen_env.insert(env_name.to_ascii_lowercase()) {
                    return Err(cat4(&scope, " 的环境变量 `", env_name, "` 重复声明"));
                }
                let Some(val_str) = value.as_str() else {
                    return Err(cat3(&scope, " 的 env.", &cat2(name, " 必须是字符串")));
                };
                if val_str.len() > MAX_TEXT_BYTES || val_str.contains('\0') {
                    return Err(cat4(
                        &scope,
                        " 的环境变量 `",
                        env_name,
                        "` 包含非法字符或过长",
                    ));
                }
                if val_str.is_empty() || val_str == SCRUBBED_PLACEHOLDER {
                    continue;
                }
                let secret_value = if is_env_placeholder(val_str) {
                    String::new()
                } else {
                    val_str.to_string()
                };
                env_secrets.push(ParsedSecret {
                    kind: "env",
                    name: env_name.to_string(),
                    bearer: false,
                    value: secret_value,
                });
            }
        }
        Some(_) => return Err(cat2(&scope, " 的 env 必须是键值对对象")),
    }

    let id = key_hint
        .or_else(|| obj.get("id").and_then(Value::as_str))
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_default();

    if let Some(raw_url) = raw_url {
        if !args.is_empty()
            || !env_secrets.is_empty()
            || obj.get("env").is_some_and(|v| !v.is_null())
        {
            return Err(cat3("HTTP ", &scope, " 不支持 args 或 env 字段"));
        }
        let (clean_url, mut url_secrets) = scrub_url_secrets(raw_url);
        let clean_url = validate_mcp_endpoint_url(&clean_url)?;
        let mut secrets = Vec::new();
        let mut seen_headers = BTreeSet::new();
        match obj.get("headers") {
            None | Some(Value::Null) => {}
            Some(Value::Object(headers)) => {
                for (hname, hval) in headers {
                    let Some(raw_val) = hval.as_str().map(str::trim).filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    if raw_val == SCRUBBED_PLACEHOLDER {
                        continue;
                    }
                    let lower = hname.trim().to_ascii_lowercase();
                    if is_benign_header(&lower) {
                        continue;
                    }
                    if !safe_header(&lower) {
                        return Err(cat4(
                            &scope,
                            " 的请求头 `",
                            hname,
                            "` 不合法或属于受保护传输头",
                        ));
                    }
                    if !seen_headers.insert(lower.clone()) {
                        return Err(cat4(&scope, " 的请求头 `", &lower, "` 重复声明"));
                    }
                    let (bearer, raw_secret) = if lower == "authorization" {
                        if let Some(rest) = strip_bearer_prefix(raw_val) {
                            (true, rest)
                        } else {
                            (false, raw_val)
                        }
                    } else {
                        (false, raw_val)
                    };
                    if raw_secret.is_empty() || raw_secret == SCRUBBED_PLACEHOLDER {
                        continue;
                    }
                    let value = if is_env_placeholder(raw_secret) {
                        String::new()
                    } else {
                        raw_secret.to_string()
                    };
                    secrets.push(ParsedSecret {
                        kind: "header",
                        name: hname.trim().to_string(),
                        bearer,
                        value,
                    });
                }
            }
            Some(_) => return Err(cat2(&scope, " 的 headers 必须是键值对对象")),
        }
        for s in url_secrets.drain(..) {
            if seen_headers.insert(s.name.to_ascii_lowercase()) {
                secrets.push(s);
            }
        }
        if secrets.len() > MAX_HEADERS {
            return Err(cat2(&scope, " 最多配置 16 个鉴权请求头"));
        }
        let label = obj
            .get("label")
            .or_else(|| obj.get("name"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or(key_hint)
            .map(|s| clean_text(s, 80))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| derive_label_from_url(&clean_url));
        return Ok(Some(ParsedServer {
            id,
            label,
            transport: "http",
            url: clean_url,
            command: String::new(),
            args: Vec::new(),
            secrets,
        }));
    }

    let cmd = validate_stdio_command(command.as_deref().unwrap_or_default())
        .map_err(|e| cat3(&scope, "：", &e))?;
    validate_stdio_args(&cmd, &args, &scope)?;
    let label = obj
        .get("label")
        .or_else(|| obj.get("name"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(key_hint)
        .map(|s| clean_text(s, 80))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| derive_label_from_command(&cmd));
    Ok(Some(ParsedServer {
        id,
        label,
        transport: "stdio",
        url: String::new(),
        command: cmd,
        args,
        secrets: env_secrets,
    }))
}

pub(super) fn parse_json_import(
    trimmed: &str,
) -> Result<(Vec<ParsedServer>, String, bool), String> {
    let mut root: Value = serde_json::from_str(trimmed)
        .map_err(|e| crate::cat2("JSON 格式解析失败：", &e.to_string()))?;
    let Some(root_obj) = root.as_object() else {
        return Err(
            "JSON 顶层应为对象，例如 {\"mcpServers\": {\"context7\": {\"url\": \"https://...\"}}}"
                .into(),
        );
    };

    let mut servers = Vec::new();
    if !root_obj.contains_key("mcpServers")
        && !root_obj.contains_key("servers")
        && is_direct_server_object(root_obj)
    {
        if let Some(item) = parse_json_server_entry(None, root_obj)? {
            servers.push(item);
        }
    } else {
        let map = root_obj
            .get("mcpServers")
            .or_else(|| root_obj.get("servers"))
            .and_then(Value::as_object)
            .unwrap_or(root_obj);
        if map.is_empty() {
            return Err("未在 JSON 中找到任何 MCPs 条目".into());
        }
        let mut seen_ids = BTreeSet::new();
        for (key, val) in map {
            let Some(obj) = val.as_object() else {
                continue;
            };
            let normalized = key.trim().to_ascii_lowercase();
            if normalized.is_empty() {
                return Err("MCPs 条目键名不能为空".into());
            }
            let Some(item) = parse_json_server_entry(Some(key.trim()), obj)? else {
                continue;
            };
            if !seen_ids.insert(normalized) {
                return Err(cat3("JSON 中存在重复的 MCPs 标识 `", key, "`"));
            }
            servers.push(item);
        }
    }

    if servers.is_empty() {
        return Err("未在 JSON 中找到包含 `url` 或 `command` 字段的 MCPs".into());
    }
    let has_secrets = servers
        .iter()
        .any(|s| s.secrets.iter().any(|sec| !sec.value.is_empty()));
    let scrubbed_changed = scrub_json_value(&mut root);
    let scrubbed_text = if scrubbed_changed {
        serde_json::to_string_pretty(&root).unwrap_or_else(|_| trimmed.to_string())
    } else {
        trimmed.to_string()
    };
    Ok((servers, scrubbed_text, has_secrets || scrubbed_changed))
}
