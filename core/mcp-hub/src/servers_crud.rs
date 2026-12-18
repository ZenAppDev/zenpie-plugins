//! MCP 服务配置校验、URL/Slug 去重、传输 Schema 归一化及增删 `settings` 构型（纯 Rust，
//! 供 `ui-decl#invoke-action` 调用；**绝不接触或接收任何明文密钥**）。

#[cfg(test)]
mod tests;
mod upsert;

use std::collections::BTreeSet;

use serde_json::Value;
use zenpie_plugins_kit::net::{clean_text, parse_http_url};

use crate::import::{
    MAX_ENV_VARS, MAX_HEADERS, validate_mcp_endpoint_url, validate_stdio_args,
    validate_stdio_command,
};
use crate::registry::{canonical_mcp_slug, is_generic_mcp_slug, safe_header};
use crate::{
    AuthHeader, EnvVar, cat2, cat3, cat4, cat5, is_valid_env_name, normalize_auth_headers,
    opt_str_trimmed, opt_str_val, parse_auth_headers, parse_env_vars, set_field, strs_to_json,
    u_str,
};

pub use upsert::prepare_upsert_action;

const MAX_URL_BYTES: usize = 2048;

/// 将 MCP 远程端点 URL 规范化用于去重比对（小写协议与主机、去掉默认端口 `:80`/`:443` 与路径末尾 `/`、忽略 `#fragment`）。
pub fn normalize_mcp_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Ok(parsed) = parse_http_url(trimmed) {
        let host = parsed.host_lower();
        let host_part = if parsed.is_ipv6 {
            cat3("[", &host, "]")
        } else {
            host
        };
        let port = match (parsed.scheme.as_str(), parsed.port) {
            ("http", Some(80)) | ("https", Some(443)) | (_, None) => String::new(),
            (_, Some(p)) => cat2(":", &u_str(p as usize)),
        };
        let (path_raw, query_part) = match parsed.path_and_query.split_once('?') {
            Some((p, q)) => (p, cat2("?", q)),
            None => (parsed.path_and_query.as_str(), String::new()),
        };
        let path = path_raw.trim_end_matches('/');
        let mut out = cat5(&parsed.scheme, "://", &host_part, &port, path);
        out.push_str(&query_part);
        out
    } else {
        trimmed
            .split('#')
            .next()
            .unwrap_or(trimmed)
            .trim_end_matches('/')
            .to_ascii_lowercase()
    }
}

/// 在 `settings.servers[]` 中检测是否存在重复服务（按规范 ID、规范 URL 或 Registry 名称/核心 slug）。
pub fn find_duplicate_server(
    settings: &Value,
    candidate_id: Option<&str>,
    candidate_url: Option<&str>,
    candidate_registry_name: Option<&str>,
    skip_server_id: Option<&str>,
) -> Option<(String, String)> {
    let cand_id = candidate_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    let cand_id_slug = cand_id
        .as_deref()
        .map(canonical_mcp_slug)
        .filter(|s| s.len() >= 3 && !is_generic_mcp_slug(s));
    let cand_url = candidate_url
        .map(normalize_mcp_url)
        .filter(|s| !s.is_empty());
    let cand_reg = candidate_registry_name
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let cand_reg_slug = cand_reg
        .map(canonical_mcp_slug)
        .filter(|s| s.len() >= 3 && !is_generic_mcp_slug(s));

    for rec in settings
        .get("servers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(rec_id) = rec
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        if skip_server_id.is_some_and(|skip| skip.eq_ignore_ascii_case(rec_id)) {
            continue;
        }
        let rec_label = rec
            .get("label")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(rec_id);
        let rec_id_slug = canonical_mcp_slug(rec_id);

        if let Some(cid) = cand_id.as_deref()
            && (rec_id.eq_ignore_ascii_case(cid)
                || cand_id_slug
                    .as_deref()
                    .is_some_and(|cs| !rec_id_slug.is_empty() && cs == rec_id_slug))
        {
            return Some((
                rec_id.to_string(),
                cat4(
                    "MCP 服务「",
                    rec_label,
                    "」（ID: ",
                    &cat2(rec_id, "）已存在，请在列表中直接编辑"),
                ),
            ));
        }

        if let Some(curl) = cand_url.as_deref() {
            let rec_url = rec
                .get("url")
                .and_then(Value::as_str)
                .map(normalize_mcp_url)
                .unwrap_or_default();
            if !rec_url.is_empty() && rec_url == curl {
                return Some((
                    rec_id.to_string(),
                    cat4(
                        "相同地址的 MCP 服务「",
                        rec_label,
                        "」（",
                        &cat2(rec_id, "）已存在，请在列表中直接编辑"),
                    ),
                ));
            }
        }

        if let Some(reg) = cand_reg {
            let rec_reg = rec
                .get("source")
                .and_then(|s| s.get("registry_name"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if rec_reg.is_some_and(|existing| existing.eq_ignore_ascii_case(reg)) {
                return Some((
                    rec_id.to_string(),
                    cat4(
                        "MCP 服务「",
                        rec_label,
                        "」（",
                        &cat2(rec_id, "）已从 Registry 添加，请在列表中直接编辑"),
                    ),
                ));
            }
            if cand_reg_slug
                .as_deref()
                .is_some_and(|rs| !rec_id_slug.is_empty() && rs == rec_id_slug)
            {
                return Some((
                    rec_id.to_string(),
                    cat4(
                        "MCP 服务「",
                        rec_label,
                        "」（",
                        &cat2(rec_id, "）已存在，请在列表中直接编辑"),
                    ),
                ));
            }
        }
    }
    None
}

fn resolved_header_refs(record: &Value) -> Vec<AuthHeader> {
    let legacy_pool = opt_str_trimmed(record, "auth_pool");
    normalize_auth_headers(&parse_auth_headers(record), legacy_pool)
}

/// 收集单条服务记录上的 env 引用；`raw_for_cleanup == true` 时保留非严格变量名以便安全清理/防误删池。
fn collect_env_refs(record: &Value, raw_for_cleanup: bool) -> Vec<EnvVar> {
    if !raw_for_cleanup {
        return parse_env_vars(record);
    }
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for item in record
        .get("env")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(name) = opt_str_trimmed(item, "name") else {
            continue;
        };
        let Some(pool) = opt_str_trimmed(item, "pool") else {
            continue;
        };
        if seen.insert(name.to_ascii_lowercase()) {
            out.push(EnvVar {
                name: name.to_string(),
                pool: pool.to_string(),
            });
        }
    }
    out
}

fn collect_generic_pool_refs(val: &Value, pools: &mut BTreeSet<String>) {
    match val {
        Value::Object(map) => {
            for (k, v) in map {
                if (k == "pool" || k == "auth_pool" || k == "client_secret_pool")
                    && let Some(p) = v.as_str().map(str::trim).filter(|s| !s.is_empty())
                {
                    pools.insert(p.to_string());
                } else {
                    collect_generic_pool_refs(v, pools);
                }
            }
        }
        Value::Array(arr) => {
            for item in arr {
                collect_generic_pool_refs(item, pools);
            }
        }
        _ => {}
    }
}

pub(crate) fn referenced_pools_in_settings(
    settings: &Value,
    skip_server_id: Option<&str>,
) -> BTreeSet<String> {
    let mut pools = BTreeSet::new();
    for srv in settings
        .get("servers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let sid = srv.get("id").and_then(Value::as_str);
        if skip_server_id.is_some() && sid == skip_server_id {
            continue;
        }
        for h in resolved_header_refs(srv) {
            pools.insert(h.pool);
        }
        for e in collect_env_refs(srv, true) {
            pools.insert(e.pool);
        }
        for p in crate::oauth::oauth_pools_in_record(srv) {
            pools.insert(p);
        }
    }
    if let Some(map) = settings.as_object() {
        for (k, v) in map {
            if k != "servers" {
                collect_generic_pool_refs(v, &mut pools);
            }
        }
    }
    pools
}

fn ensure_mcp_settings_arrays(settings: &mut Value) -> Result<(), String> {
    let Some(obj) = settings.as_object_mut() else {
        return Err("MCP 设置必须是 JSON 对象".into());
    };
    for key in ["servers", "assignments"] {
        match obj.get(key) {
            None => {
                obj.insert(key.into(), Value::Array(Vec::new()));
            }
            Some(v) if !v.is_array() => {
                return Err(cat3("MCP 设置 ", key, " 格式无效"));
            }
            Some(_) => {}
        }
    }
    Ok(())
}

fn clean_label(raw: &str) -> String {
    clean_text(raw.trim(), 120)
}

fn generate_server_id(label: &str, host: &str, used: impl Fn(&str) -> bool) -> String {
    let seed = if label.chars().any(|c| c.is_ascii_alphanumeric()) {
        label
    } else {
        host
    };
    let slug: String = seed
        .chars()
        .take(32)
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = slug.trim_matches('-');
    let base = if trimmed.is_empty() {
        "mcp-server".to_string()
    } else if trimmed.starts_with("mcp-") {
        trimmed.to_string()
    } else {
        cat2("mcp-", trimmed)
    };
    if !used(&base) {
        return base;
    }
    for n in 2.. {
        let candidate = cat3(&base, "-", &u_str(n));
        if !used(&candidate) {
            return candidate;
        }
    }
    unreachable!("无限递增序号必有可用 id")
}

fn allocate_pool_name(
    server_id: &str,
    idx: usize,
    prefer_server_id: bool,
    used: &BTreeSet<String>,
) -> String {
    if prefer_server_id && !used.contains(server_id) {
        return server_id.to_string();
    }
    let base = cat4("mcp-", server_id, "-", &u_str(idx));
    if !used.contains(&base) {
        return base;
    }
    for n in 2.. {
        let candidate = cat3(&base, "-", &u_str(n));
        if !used.contains(&candidate) {
            return candidate;
        }
    }
    unreachable!("无限递增序号必有可用 pool 名称")
}

fn parse_and_normalize_url(raw: &str, allow_local: bool) -> Result<(String, String), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_URL_BYTES {
        return Err("MCP 端点 URL 不能为空且长度不超过 2048".into());
    }
    if trimmed.contains(['{', '}']) {
        return Err("MCP 端点 URL 不能包含未替换的占位符 `{...}`".into());
    }
    let parsed = parse_http_url(trimmed).map_err(|e| cat2("MCP 端点 URL 无效：", &e))?;
    if parsed.fragment.is_some() {
        return Err("MCP 端点 URL 不能包含 `#` 片段".into());
    }
    let host = parsed.host_lower();
    if host.is_empty() {
        return Err("MCP 端点 URL 缺少主机名".into());
    }
    if !allow_local {
        let validated = validate_mcp_endpoint_url(trimmed)?;
        return Ok((validated, host));
    }
    Ok((trimmed.to_string(), host))
}

#[derive(Debug, Clone)]
pub(super) struct SecretInputMeta {
    pub(super) index: usize,
    pub(super) name: String,
    pub(super) bearer: bool,
    pub(super) requested_pool: Option<String>,
    pub(super) has_value: bool,
}

#[derive(Debug, Clone)]
struct SecretOp {
    kind: &'static str,
    index: usize,
    name: String,
    pool: String,
    existed_on_server: bool,
    has_value: bool,
}

impl SecretOp {
    fn to_json(&self) -> Value {
        jobj!(
            "kind": self.kind,
            "index": self.index,
            "name": self.name.as_str(),
            "pool": self.pool.as_str(),
            "existed_on_server": self.existed_on_server,
            "has_value": self.has_value,
        )
    }
}

/// 校验并规范化一条密钥条目的名称：环境变量名走 `is_valid_env_name`，请求头名转小写后走
/// `safe_header`，再按小写查重。导入（`import::validate_declared_secrets`）与增改
/// （`parse_secret_meta_inputs`）两个入口共用同一套校验。返回 `(raw_name, name)`，
/// `raw_name` 供导入入口拼接报错文案。
pub(crate) fn normalize_secret_name<'a>(
    item: &'a Value,
    is_env: bool,
    seen: &mut BTreeSet<String>,
) -> Result<(&'a str, String), String> {
    let raw_name = item.get("name").and_then(Value::as_str).unwrap_or_default();
    let name = if is_env {
        let trimmed = raw_name.trim();
        if !is_valid_env_name(trimmed) {
            return Err(cat3("环境变量名 `", raw_name, "` 不合法"));
        }
        trimmed.to_string()
    } else {
        let lower = raw_name.trim().to_ascii_lowercase();
        if !safe_header(&lower) {
            return Err(cat3(
                "请求头名称 `",
                raw_name,
                "` 不合法或属于受保护的传输头",
            ));
        }
        lower
    };
    if !seen.insert(name.to_ascii_lowercase()) {
        return Err(cat3(
            if is_env {
                "环境变量 `"
            } else {
                "请求头 `"
            },
            &name,
            "` 重复声明",
        ));
    }
    Ok((raw_name, name))
}

fn parse_secret_meta_inputs(
    raw: Option<&Value>,
    is_env: bool,
) -> Result<Option<Vec<SecretInputMeta>>, String> {
    let Some(val) = raw.filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let field = if is_env { "env" } else { "auth_headers" };
    let arr = val.as_array().ok_or_else(|| cat2(field, " 必须是数组"))?;
    let limit = if is_env { MAX_ENV_VARS } else { MAX_HEADERS };
    if arr.len() > limit {
        return Err(if is_env {
            "单个 stdio MCP 服务最多配置 64 个环境变量".into()
        } else {
            "单个 MCP 服务最多配置 16 个鉴权请求头".into()
        });
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(arr.len());
    for (index, item) in arr.iter().enumerate() {
        let (_, name) = normalize_secret_name(item, is_env, &mut seen)?;
        let has_value = item
            .get("has_value")
            .and_then(Value::as_bool)
            .unwrap_or_else(|| {
                item.get("secret").and_then(Value::as_str).is_some_and(|s| {
                    if is_env {
                        !s.is_empty()
                    } else {
                        !s.trim().is_empty()
                    }
                })
            });
        out.push(SecretInputMeta {
            index,
            name,
            bearer: !is_env && item.get("bearer").and_then(Value::as_bool).unwrap_or(false),
            requested_pool: opt_str_trimmed(item, "pool").map(str::to_string),
            has_value,
        });
    }
    Ok(Some(out))
}

fn parse_string_array_opt(raw: Option<&Value>, field: &str) -> Result<Option<Vec<String>>, String> {
    let Some(val) = raw.filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let arr = val
        .as_array()
        .ok_or_else(|| cat2(field, " 必须是字符串数组"))?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item
            .as_str()
            .ok_or_else(|| cat2(field, " 元素必须是字符串"))?;
        out.push(s.to_string());
    }
    Ok(Some(out))
}

fn normalize_stdio(command: &str, args: &[String]) -> Result<(String, Vec<String>), String> {
    let cmd = validate_stdio_command(command)?;
    validate_stdio_args(&cmd, args, "stdio MCP ")?;
    Ok((cmd, args.to_vec()))
}

fn apply_server_auth_fields(record: &mut Value, headers: &[AuthHeader]) {
    let Some(obj) = record.as_object_mut() else {
        return;
    };
    obj.remove("auth_pool");
    if headers.is_empty() {
        obj.remove("auth_headers");
        return;
    }
    let json_headers: Vec<Value> = headers
        .iter()
        .map(|h| jobj!("name": h.name.as_str(), "pool": h.pool.as_str(), "bearer": h.bearer))
        .collect();
    obj.insert("auth_headers".into(), Value::Array(json_headers));
}

fn apply_server_env_fields(record: &mut Value, env: &[EnvVar]) {
    let Some(obj) = record.as_object_mut() else {
        return;
    };
    if env.is_empty() {
        obj.remove("env");
        return;
    }
    let json_env: Vec<Value> = env
        .iter()
        .map(|e| jobj!("name": e.name.as_str(), "pool": e.pool.as_str()))
        .collect();
    obj.insert("env".into(), Value::Array(json_env));
}

fn collect_string_set(v: Option<&Value>) -> BTreeSet<String> {
    v.and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

fn parse_settings_object(call: &Value) -> Result<Value, String> {
    match call.get("settings") {
        None | Some(Value::Null) => Ok(Value::Object(serde_json::Map::new())),
        Some(v) => {
            let mut settings = v.clone();
            ensure_mcp_settings_arrays(&mut settings)?;
            Ok(settings)
        }
    }
}

struct PoolPlanSpec<'a> {
    kind: &'static str,
    pool_prefix: &'a str,
    prefer_single_id: bool,
    require_all_values_msg: bool,
}

struct PlannedPoolRefs {
    entries: Vec<(String, String, bool)>,
    secret_ops: Vec<SecretOp>,
    orphan_pools: Vec<String>,
}

fn plan_pool_refs(
    spec: PoolPlanSpec<'_>,
    inputs: Vec<SecretInputMeta>,
    old_pairs: &[(String, String)],
    pools_with_keys: &BTreeSet<String>,
    used_pools: &mut BTreeSet<String>,
    other_referenced: &BTreeSet<String>,
) -> Result<PlannedPoolRefs, String> {
    let is_env = spec.kind == "env";
    let old_by_name: Vec<(String, String)> = old_pairs
        .iter()
        .map(|(n, p)| (n.to_ascii_lowercase(), p.clone()))
        .collect();
    let old_pool_set: BTreeSet<String> = old_pairs.iter().map(|(_, p)| p.clone()).collect();

    let mut entries = Vec::with_capacity(inputs.len());
    let mut next_pool_set = BTreeSet::new();
    let mut secret_ops = Vec::with_capacity(inputs.len());

    for item in inputs {
        let name_low = item.name.to_ascii_lowercase();
        let pool = item
            .requested_pool
            .filter(|p| old_pool_set.contains(p) && !next_pool_set.contains(p))
            .or_else(|| {
                old_by_name
                    .iter()
                    .find(|(n, p)| n == &name_low && !next_pool_set.contains(p))
                    .map(|(_, p)| p.clone())
            })
            .unwrap_or_else(|| {
                let allocated = allocate_pool_name(
                    spec.pool_prefix,
                    item.index,
                    spec.prefer_single_id,
                    used_pools,
                );
                used_pools.insert(allocated.clone());
                allocated
            });
        let existed_on_server = old_pool_set.contains(&pool);
        if !item.has_value && !existed_on_server && !pools_with_keys.contains(&pool) {
            let err_msg = match (is_env, spec.require_all_values_msg) {
                (true, true) => cat3("请填写环境变量 `", &item.name, "` 的值"),
                (true, false) => cat3("新增环境变量 `", &item.name, "` 时必须填写值"),
                (false, _) if old_pairs.is_empty() && pools_with_keys.is_empty() => {
                    cat3("请填写请求头 `", &item.name, "` 的密钥")
                }
                (false, _) => cat3("新增请求头 `", &item.name, "` 时必须填写密钥"),
            };
            return Err(err_msg);
        }
        next_pool_set.insert(pool.clone());
        secret_ops.push(SecretOp {
            kind: spec.kind,
            index: item.index,
            name: item.name.clone(),
            pool: pool.clone(),
            existed_on_server,
            has_value: item.has_value,
        });
        entries.push((item.name, pool, item.bearer));
    }

    let orphan_pools = old_pool_set
        .iter()
        .filter(|p| !next_pool_set.contains(*p) && !other_referenced.contains(*p))
        .cloned()
        .collect();
    Ok(PlannedPoolRefs {
        entries,
        secret_ops,
        orphan_pools,
    })
}

/// `ui-decl#invoke-action("mcp-server-check-duplicate")` 实现。
pub fn check_duplicate_action(call: &Value) -> Value {
    let settings = call.get("settings").unwrap_or(&Value::Null);
    let cand_id = opt_str_trimmed(call, "candidate_id").or_else(|| opt_str_trimmed(call, "id"));
    let cand_url = opt_str_trimmed(call, "candidate_url").or_else(|| opt_str_trimmed(call, "url"));
    let cand_reg = opt_str_trimmed(call, "candidate_registry_name")
        .or_else(|| opt_str_trimmed(call, "registry_name"));
    let skip_id =
        opt_str_trimmed(call, "skip_server_id").or_else(|| opt_str_trimmed(call, "skip_id"));

    match find_duplicate_server(settings, cand_id, cand_url, cand_reg, skip_id) {
        Some((matched_id, message)) => jobj!(
            "duplicate": true,
            "matched_id": matched_id,
            "message": message,
        ),
        None => jobj!(
            "duplicate": false,
            "matched_id": Value::Null,
            "message": Value::Null,
        ),
    }
}

/// `ui-decl#invoke-action("mcp-server-list-normalized")` 实现。
/// 将 `settings.servers[]` 归一化为标准条目元数据（绝不包含明文密钥，宿主仅需补充 KeyPool 状态）。
pub fn list_normalized_action(call: &Value) -> Value {
    let settings = call.get("settings").unwrap_or(&Value::Null);
    let plugin_id = opt_str_trimmed(call, "plugin_id");
    let mut servers_out = Vec::new();

    for record in settings
        .get("servers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(id) = opt_str_trimmed(record, "id") else {
            continue;
        };
        let label = opt_str_trimmed(record, "label").unwrap_or(id);
        let url = record
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let command = opt_str_trimmed(record, "command");
        let args_list: Vec<String> = record
            .get("args")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let args = strs_to_json(&args_list);
        let env: Vec<Value> = collect_env_refs(record, true)
            .into_iter()
            .map(|e| jobj!("name": e.name, "pool": e.pool))
            .collect();
        let auth_pool = opt_str_trimmed(record, "auth_pool");
        let auth_headers: Vec<Value> = resolved_header_refs(record)
            .into_iter()
            .map(|h| jobj!("name": h.name, "pool": h.pool, "bearer": h.bearer))
            .collect();
        let oauth = crate::oauth::normalized_oauth_json(record).unwrap_or(Value::Null);
        let mut item = jobj!(
            "id": id,
            "canonical_slug": canonical_mcp_slug(id),
            "label": label,
            "url": url,
            "command": opt_str_val(command),
            "args": args,
            "env": env,
            "auth_pool": opt_str_val(auth_pool),
            "auth_headers": auth_headers,
            "oauth": oauth,
            "source": record.get("source").cloned().unwrap_or(Value::Null),
        );
        if let Some(pid) = plugin_id {
            set_field(&mut item, "plugin_id", Value::String(pid.to_owned()));
        }
        servers_out.push(item);
    }

    jobj!("servers": servers_out)
}

/// `ui-decl#invoke-action("mcp-server-prepare-delete")` 实现。
pub fn prepare_delete_action(call: &Value) -> Result<Value, String> {
    let id = opt_str_trimmed(call, "id").ok_or_else(|| "缺少待删除的 MCP 服务 ID".to_string())?;
    let mut settings = parse_settings_object(call)?;
    ensure_mcp_settings_arrays(&mut settings)?;

    let Some(server_idx) = settings
        .get("servers")
        .and_then(Value::as_array)
        .and_then(|arr| {
            arr.iter()
                .position(|e| e.get("id").and_then(Value::as_str) == Some(id))
        })
    else {
        return Ok(jobj!(
            "ok": false,
            "not_found": true,
            "id": id,
            "message": cat3("MCP 服务 `", id, "`"),
        ));
    };

    let server_rec = &settings
        .get("servers")
        .and_then(Value::as_array)
        .expect("validated")[server_idx];
    let owned_pools: BTreeSet<String> = resolved_header_refs(server_rec)
        .into_iter()
        .map(|h| h.pool)
        .chain(
            collect_env_refs(server_rec, true)
                .into_iter()
                .map(|e| e.pool),
        )
        .chain(crate::oauth::oauth_pools_in_record(server_rec))
        .collect();
    let other_referenced = referenced_pools_in_settings(&settings, Some(id));

    if let Some(servers) = settings.get_mut("servers").and_then(Value::as_array_mut) {
        servers.remove(server_idx);
    }
    if let Some(assignments) = settings
        .get_mut("assignments")
        .and_then(Value::as_array_mut)
    {
        assignments.retain(|item| item.get("id").and_then(Value::as_str) != Some(id));
    }

    let orphan_pools: Vec<Value> = owned_pools
        .into_iter()
        .filter(|p| !other_referenced.contains(p))
        .map(Value::String)
        .collect();

    Ok(jobj!(
        "ok": true,
        "not_found": false,
        "id": id,
        "settings": settings,
        "orphan_pools": orphan_pools,
    ))
}
