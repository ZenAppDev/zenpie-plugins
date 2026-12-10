//! 仓库级静态门禁：
//! 1. Rust 代码卫生门禁：严禁任何 `mod.rs`、严禁 `#[allow(...)]` / `#![allow(...)]` / `dead_code` 豁免；
//! 2. `catalogs/mcp-curated.json` 精选 MCP 黄页清单 Schema 与 HTTPS 域名一致性校验。

use std::collections::BTreeSet;
use std::path::Path;

use serde_json::Value;

/// 检查全部受跟踪/源码目录中的 `.rs` 文件是否违反仓库 Rust 门禁。
pub fn check_rust_gate(root: &Path) -> Result<usize, String> {
    let mut violations = Vec::new();
    let mut checked = 0usize;
    scan_dir(root, root, &mut checked, &mut violations)?;
    if violations.is_empty() {
        Ok(checked)
    } else {
        Err(format!(
            "Rust 静态门禁发现 {} 处违规：\n{}",
            violations.len(),
            violations.join("\n")
        ))
    }
}

fn scan_dir(
    root: &Path,
    dir: &Path,
    checked: &mut usize,
    violations: &mut Vec<String>,
) -> Result<(), String> {
    let entries = std::fs::read_dir(dir).map_err(|e| format!("读取目录 {}：{e}", dir.display()))?;
    let mut paths = Vec::new();
    for entry in entries.filter_map(Result::ok) {
        paths.push(entry.path());
    }
    paths.sort();

    for path in paths {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        if path.is_dir() {
            if matches!(name, "target" | ".git" | ".zenpie-src" | "dist" | "dist2") {
                continue;
            }
            scan_dir(root, &path, checked, violations)?;
            continue;
        }
        if path.extension().and_then(|e| e.to_str()) != Some("rs") {
            continue;
        }
        *checked += 1;
        let rel = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .display()
            .to_string()
            .replace('\\', "/");
        if name == "mod.rs" {
            violations.push(format!(
                "{rel}: 禁止使用 mod.rs，请改用同名 `<module>.rs` 文件"
            ));
        }
        let text = std::fs::read_to_string(&path).map_err(|e| format!("读取 {rel}：{e}"))?;
        check_rust_source(&rel, &text, violations);
    }
    Ok(())
}

/// 逐行检查源码中是否出现 lint 豁免属性（构造匹配字面量时拆分以免自身命中）。
pub fn check_rust_source(rel: &str, source: &str, violations: &mut Vec<String>) {
    let forbidden: [(&str, &str); 5] = [
        (concat!("#[", "allow("), "禁止使用 lint 豁免属性"),
        (concat!("#![", "allow("), "禁止使用 crate 级 lint 豁免属性"),
        (
            concat!("#[", "expect(", "dead_code"),
            "禁止使用 dead_code 豁免属性",
        ),
        (
            concat!("#![", "expect(", "dead_code"),
            "禁止使用 crate 级 dead_code 豁免属性",
        ),
        (
            concat!("dead_", "code"),
            "禁止出现 dead_code 相关豁免或标记",
        ),
    ];

    for (idx, raw_line) in source.lines().enumerate() {
        let trimmed = raw_line.trim();
        if trimmed.starts_with("//") {
            continue;
        }
        let code = strip_line_comment(raw_line);
        for (needle, reason) in forbidden {
            if needle == concat!("dead_", "code") {
                // 只拦截属性上下文中的 dead_code（避免误伤文档字符串里的说明词）
                let compact: String = code.chars().filter(|c| !c.is_whitespace()).collect();
                if compact.contains(concat!("[", "allow(", "dead_code"))
                    || compact.contains(concat!("[", "expect(", "dead_code"))
                    || compact.contains(concat!("allow(dead_", "code"))
                {
                    violations.push(format!("{rel}:{}: {reason}", idx + 1));
                }
            } else if code.contains(needle) {
                violations.push(format!("{rel}:{}: {reason}", idx + 1));
            }
        }
    }
}

fn strip_line_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut in_str = false;
    let mut escaped = false;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_str = false;
            }
        } else if b == b'"' {
            in_str = true;
        } else if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            return &line[..i];
        }
        i += 1;
    }
    line
}

/// 校验 `catalogs/mcp-curated.json` 的结构完整性、唯一性与 HTTPS 域名一致性。
pub fn check_mcp_curated_catalog(root: &Path) -> Result<usize, String> {
    let path = root.join("catalogs/mcp-curated.json");
    let raw =
        std::fs::read(&path).map_err(|e| format!("读取 catalogs/mcp-curated.json 失败：{e}"))?;
    let val: Value = serde_json::from_slice(&raw)
        .map_err(|e| format!("catalogs/mcp-curated.json 不是合法 JSON：{e}"))?;
    validate_curated_catalog_value(&val)
}

pub fn validate_curated_catalog_value(val: &Value) -> Result<usize, String> {
    let mut errors = Vec::new();
    if val["schema_version"].as_u64() != Some(1) {
        errors.push("catalogs/mcp-curated.json: schema_version 必须为 1".to_string());
    }
    if val["updated_at"]
        .as_str()
        .is_none_or(|s| s.trim().is_empty())
    {
        errors.push("catalogs/mcp-curated.json: 缺少非空 updated_at".to_string());
    }
    let Some(servers) = val["servers"].as_array() else {
        return Err("catalogs/mcp-curated.json: 缺少 servers 数组".into());
    };
    if servers.is_empty() {
        errors.push("catalogs/mcp-curated.json: servers 不能为空".to_string());
    }

    let mut seen_names = BTreeSet::new();
    for (idx, item) in servers.iter().enumerate() {
        let label = item["name"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .map_or_else(|| format!("servers[{idx}]"), str::to_string);
        for field in ["name", "title", "description", "url", "host"] {
            if item[field].as_str().is_none_or(|s| s.trim().is_empty()) {
                errors.push(format!("{label}: 缺少非空字符串字段 {field}"));
            }
        }
        if let Some(name) = item["name"].as_str()
            && !seen_names.insert(name.to_string())
        {
            errors.push(format!("{name}: servers 条目重复"));
        }
        if let (Some(url), Some(host)) = (item["url"].as_str(), item["host"].as_str()) {
            if let Some(rest) = url.strip_prefix("https://") {
                let url_host = rest
                    .split(['/', '?', '#'])
                    .next()
                    .unwrap_or_default()
                    .split(':')
                    .next()
                    .unwrap_or_default();
                if !url_host.eq_ignore_ascii_case(host) {
                    errors.push(format!(
                        "{label}: host `{host}` 与 url 主机 `{url_host}` 不一致"
                    ));
                }
            } else {
                errors.push(format!("{label}: url `{url}` 必须以 https:// 开头"));
            }
            if !zenpie_host::valid_allow_host(host) {
                errors.push(format!("{label}: host `{host}` 不是合法主机名"));
            }
        }
        if let Some(headers) = item["headers"].as_array() {
            for (hidx, h) in headers.iter().enumerate() {
                if h["name"].as_str().is_none_or(|s| s.trim().is_empty()) {
                    errors.push(format!("{label}: headers[{hidx}] 缺少非空 name"));
                }
                if !h["required"].is_boolean() || !h["bearer"].is_boolean() {
                    errors.push(format!(
                        "{label}: headers[{hidx}] 的 required / bearer 必须为布尔值"
                    ));
                }
            }
        } else {
            errors.push(format!("{label}: 缺少 headers 数组"));
        }
        if !item["keywords"].as_array().is_some_and(|arr| {
            !arr.is_empty()
                && arr
                    .iter()
                    .all(|k| k.as_str().is_some_and(|s| !s.trim().is_empty()))
        }) {
            errors.push(format!("{label}: keywords 必须是非空字符串数组"));
        }
    }

    if errors.is_empty() {
        Ok(servers.len())
    } else {
        Err(errors.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rust_source_gate_blocks_allow_and_permits_clean_code() {
        let mut violations = Vec::new();
        let bad = format!(
            "{}clippy::too_many_arguments)]\nfn f() {{}}\n",
            concat!("#[", "allow(")
        );
        check_rust_source("sample.rs", &bad, &mut violations);
        assert_eq!(violations.len(), 1);

        let mut clean_violations = Vec::new();
        let comment_sample = format!(
            "// comment mentioning {} is fine\npub fn ok() -> u32 {{ 1 }}\n",
            concat!("allow(", "dead_code)")
        );
        check_rust_source("clean.rs", &comment_sample, &mut clean_violations);
        assert!(clean_violations.is_empty(), "{clean_violations:?}");
    }

    #[test]
    fn curated_catalog_validation_catches_host_mismatch_and_accepts_valid() {
        let ok = json!({
            "schema_version": 1,
            "updated_at": "2026-12-10T00:00:00Z",
            "servers": [{
                "name": "io.example/demo",
                "title": "Demo",
                "description": "Demo remote MCP",
                "url": "https://mcp.example.com/mcp",
                "host": "mcp.example.com",
                "headers": [{"name": "authorization", "description": "Token", "required": false, "bearer": true}],
                "keywords": ["demo"]
            }]
        });
        assert_eq!(validate_curated_catalog_value(&ok).expect("valid"), 1);

        let bad = json!({
            "schema_version": 1,
            "updated_at": "2026-12-10T00:00:00Z",
            "servers": [{
                "name": "io.example/bad",
                "title": "Bad",
                "description": "Bad host",
                "url": "https://mcp.example.com/mcp",
                "host": "other.example.com",
                "headers": [],
                "keywords": ["bad"]
            }]
        });
        assert!(validate_curated_catalog_value(&bad).is_err());
    }
}
