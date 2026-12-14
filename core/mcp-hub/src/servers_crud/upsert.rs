//! MCP 服务新增与更新配置构型（`mcp-server-prepare-upsert`，纯 Rust，绝不接触明文密钥）。

use std::collections::BTreeSet;

use serde_json::Value;
use zenpie_decl::{Assignment, LoadMode, Targets};

use crate::oauth::{
    allocate_named_pool, clear_oauth_runtime_fields, parse_oauth_opt_text, parse_oauth_port,
};
use crate::progressive::assignment_to_json;
use crate::{
    AuthHeader, EnvVar, cat2, cat3, del_fields, import::valid_server_id, opt_bool, opt_str_trimmed,
    opt_str_val, set_field, sort_strings_dedup, strs_to_json,
};

use super::{
    PoolPlanSpec, SecretInputMeta, SecretOp, apply_server_auth_fields, apply_server_env_fields,
    clean_label, collect_env_refs, collect_string_set, ensure_mcp_settings_arrays,
    find_duplicate_server, generate_server_id, normalize_mcp_url, normalize_stdio, opt_trimmed_str,
    parse_and_normalize_url, parse_secret_meta_inputs, parse_settings_object,
    parse_string_array_opt, plan_pool_refs, referenced_pools_in_settings, resolved_header_refs,
};

#[inline(never)]
fn conflict_resp(matched_id: &str, message: String) -> Value {
    jobj!(
        "ok": false,
        "conflict": true,
        "not_found": false,
        "matched_id": matched_id,
        "message": message,
    )
}

#[inline(never)]
fn not_found_resp(id: &str) -> Value {
    jobj!(
        "ok": false,
        "conflict": false,
        "not_found": true,
        "id": id,
        "message": cat3("MCP 服务 `", id, "`"),
    )
}

#[inline(never)]
fn allow_local_flag(call: &Value) -> bool {
    call.get("allow_local")
        .or_else(|| call.get("dev_network"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

#[inline(never)]
fn upsert_ok_resp(
    id: &str,
    is_stdio: bool,
    url_host: Option<&(String, String)>,
    settings: Value,
    secret_ops: Vec<SecretOp>,
    orphan_pools: Vec<String>,
) -> Value {
    jobj!(
        "ok": true,
        "conflict": false,
        "not_found": false,
        "id": id,
        "transport": if is_stdio { "stdio" } else { "http" },
        "url": opt_str_val(url_host.map(|(u, _)| u.as_str())),
        "host": opt_str_val(url_host.map(|(_, h)| h.as_str())),
        "settings": settings,
        "secret_ops": secret_ops.iter().map(SecretOp::to_json).collect::<Vec<_>>(),
        "orphan_pools": strs_to_json(&orphan_pools),
    )
}

struct OAuthApplyCtx<'a> {
    server_id: &'a str,
    url_changed: bool,
    used_pools: &'a mut BTreeSet<String>,
    other_referenced: &'a BTreeSet<String>,
    secret_ops: &'a mut Vec<SecretOp>,
    orphan_pools: &'a mut Vec<String>,
}

#[inline(never)]
fn push_orphan_pool(pool: Option<&str>, other: &BTreeSet<String>, orphans: &mut Vec<String>) {
    if let Some(p) = pool
        && !other.contains(p)
        && !orphans.iter().any(|x| x == p)
    {
        orphans.push(p.to_string());
    }
}

#[inline(never)]
fn apply_oauth_upsert(
    ctx: OAuthApplyCtx<'_>,
    oauth_raw: Option<&Value>,
    record: &mut Value,
) -> Result<(), String> {
    let old_oauth = record.get("oauth").filter(|v| v.is_object()).cloned();
    let Some(val) = oauth_raw.filter(|v| !v.is_null()) else {
        if ctx.url_changed
            && let Some(mut next) = old_oauth
        {
            push_orphan_pool(
                opt_str_trimmed(&next, "pool"),
                ctx.other_referenced,
                ctx.orphan_pools,
            );
            clear_oauth_runtime_fields(&mut next);
            set_field(record, "oauth", next);
        }
        return Ok(());
    };
    if !val.is_object() {
        return Err("oauth 必须是 JSON 对象".into());
    }
    if !opt_bool(val, "enabled") {
        del_fields(record, &["oauth"]);
        if let Some(ref old) = old_oauth {
            push_orphan_pool(
                opt_str_trimmed(old, "pool"),
                ctx.other_referenced,
                ctx.orphan_pools,
            );
            push_orphan_pool(
                opt_str_trimmed(old, "client_secret_pool"),
                ctx.other_referenced,
                ctx.orphan_pools,
            );
        }
        return Ok(());
    }

    let had_old_oauth = old_oauth.is_some();
    let old_cid = old_oauth
        .as_ref()
        .and_then(|o| opt_str_trimmed(o, "client_id"))
        .map(str::to_string);
    let old_cs = old_oauth
        .as_ref()
        .and_then(|o| opt_str_trimmed(o, "client_secret_pool"))
        .map(str::to_string);
    let mut next = old_oauth.unwrap_or_else(|| {
        jobj!(
            "enabled": true,
            "has_refresh_token": false,
            "retry_unavailable": false,
            "dead": false,
        )
    });
    set_field(&mut next, "enabled", Value::Bool(true));
    for bkey in ["has_refresh_token", "retry_unavailable", "dead"] {
        let v = opt_bool(&next, bkey);
        set_field(&mut next, bkey, Value::Bool(v));
    }
    if let Some(v) = val.get("client_id") {
        match parse_oauth_opt_text(v, 256, "OAuth Client ID")? {
            Some(c) => set_field(&mut next, "client_id", Value::String(c)),
            None => del_fields(&mut next, &["client_id"]),
        }
    }
    if let Some(v) = val.get("callback_port") {
        match parse_oauth_port(Some(v))? {
            Some(p) => set_field(&mut next, "callback_port", Value::from(p)),
            None => del_fields(&mut next, &["callback_port"]),
        }
    }
    if let Some(v) = val.get("scopes").or_else(|| val.get("custom_scopes")) {
        del_fields(&mut next, &["scopes"]);
        match parse_oauth_opt_text(v, 1024, "OAuth Scopes")? {
            Some(sc) => set_field(&mut next, "custom_scopes", Value::String(sc)),
            None => del_fields(&mut next, &["custom_scopes"]),
        }
    }
    let has_cid = opt_str_trimmed(&next, "client_id").is_some();
    let client_id_changed = had_old_oauth
        && val.get("client_id").is_some()
        && old_cid.as_deref() != opt_str_trimmed(&next, "client_id");
    let has_secret = opt_bool(val, "has_client_secret");
    let clear_secret = opt_bool(val, "clear_client_secret");
    if has_secret && !has_cid {
        return Err("填写 OAuth Client Secret 时必须同时填写 Client ID".into());
    }
    let secret_cleared = had_old_oauth && old_cs.is_some() && (clear_secret || !has_cid);
    let secret_added = had_old_oauth && old_cs.is_none() && has_secret && !clear_secret;
    if clear_secret || !has_cid {
        del_fields(&mut next, &["client_secret_pool"]);
        push_orphan_pool(old_cs.as_deref(), ctx.other_referenced, ctx.orphan_pools);
    } else if has_secret {
        let (pool, existed) = match old_cs {
            Some(p) => (p, true),
            None => {
                let base = cat3("mcp-", ctx.server_id, "-oauth-client");
                let allocated = allocate_named_pool(&base, ctx.used_pools);
                ctx.used_pools.insert(allocated.clone());
                (allocated, false)
            }
        };
        set_field(&mut next, "client_secret_pool", Value::String(pool.clone()));
        ctx.secret_ops.push(SecretOp {
            kind: "oauth_client_secret",
            index: 0,
            name: "oauth_client_secret".to_string(),
            pool,
            existed_on_server: existed,
            has_value: true,
        });
    } else if let Some(p) = old_cs {
        set_field(&mut next, "client_secret_pool", Value::String(p.clone()));
        ctx.secret_ops.push(SecretOp {
            kind: "oauth_client_secret",
            index: 0,
            name: "oauth_client_secret".to_string(),
            pool: p,
            existed_on_server: true,
            has_value: false,
        });
    }
    if ctx.url_changed || client_id_changed || secret_cleared || secret_added {
        push_orphan_pool(
            opt_str_trimmed(&next, "pool"),
            ctx.other_referenced,
            ctx.orphan_pools,
        );
        clear_oauth_runtime_fields(&mut next);
    }
    set_field(record, "oauth", next);
    Ok(())
}

struct CommonUpsertInputs<'a> {
    settings: Value,
    allow_local: bool,
    raw_command: Option<&'a str>,
    raw_url: Option<&'a str>,
    args_opt: Option<Vec<String>>,
    auth_opt: Option<Vec<SecretInputMeta>>,
    env_opt: Option<Vec<SecretInputMeta>>,
    oauth_raw: Option<&'a Value>,
}

fn parse_common_inputs(call: &Value) -> Result<CommonUpsertInputs<'_>, String> {
    let mut settings = parse_settings_object(call)?;
    ensure_mcp_settings_arrays(&mut settings)?;
    let oauth_raw = call.get("oauth").filter(|v| !v.is_null());
    if let Some(v) = oauth_raw
        && !v.is_object()
    {
        return Err("oauth 必须是 JSON 对象".into());
    }
    Ok(CommonUpsertInputs {
        settings,
        allow_local: allow_local_flag(call),
        raw_command: call.get("command").and_then(Value::as_str),
        raw_url: call.get("url").and_then(Value::as_str),
        args_opt: parse_string_array_opt(call.get("args"), "args")?,
        auth_opt: parse_secret_meta_inputs(call.get("auth_headers"), false)?,
        env_opt: parse_secret_meta_inputs(call.get("env"), true)?,
        oauth_raw,
    })
}

fn id_exists_in_array(settings: &Value, key: &str, id: &str) -> bool {
    settings
        .get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .any(|e| {
            e.get("id")
                .and_then(Value::as_str)
                .is_some_and(|s| s.eq_ignore_ascii_case(id))
        })
}

struct SecretGroupCtx<'a> {
    is_env: bool,
    server_id: &'a str,
    old_pairs: &'a [(String, String)],
    pools_with_keys: &'a BTreeSet<String>,
    used_pools: &'a mut BTreeSet<String>,
    other_referenced: &'a BTreeSet<String>,
    require_all: bool,
    secret_ops: &'a mut Vec<SecretOp>,
    orphan_pools: &'a mut Vec<String>,
}

#[inline(never)]
fn plan_and_apply_secret_group(
    ctx: SecretGroupCtx<'_>,
    inputs: Vec<SecretInputMeta>,
    record: &mut Value,
) -> Result<(), String> {
    let prefix = if ctx.is_env {
        cat2(ctx.server_id, "-env")
    } else {
        ctx.server_id.to_string()
    };
    let prefer_single_id =
        !ctx.is_env && inputs.len() == 1 && inputs[0].name == "authorization" && inputs[0].bearer;
    let planned = plan_pool_refs(
        PoolPlanSpec {
            kind: if ctx.is_env { "env" } else { "header" },
            pool_prefix: &prefix,
            prefer_single_id,
            require_all_values_msg: ctx.require_all,
        },
        inputs,
        ctx.old_pairs,
        ctx.pools_with_keys,
        ctx.used_pools,
        ctx.other_referenced,
    )?;
    if ctx.require_all {
        for op in &planned.secret_ops {
            if !op.has_value {
                return Err(if ctx.is_env {
                    cat3("请填写环境变量 `", &op.name, "` 的值")
                } else {
                    cat3("请填写请求头 `", &op.name, "` 的密钥")
                });
            }
        }
    }
    if ctx.is_env {
        let refs: Vec<EnvVar> = planned
            .entries
            .into_iter()
            .map(|(name, pool, _)| EnvVar { name, pool })
            .collect();
        apply_server_env_fields(record, &refs);
    } else {
        let refs: Vec<AuthHeader> = planned
            .entries
            .into_iter()
            .map(|(name, pool, bearer)| AuthHeader { name, pool, bearer })
            .collect();
        apply_server_auth_fields(record, &refs);
    }
    ctx.secret_ops.extend(planned.secret_ops);
    ctx.orphan_pools.extend(planned.orphan_pools);
    Ok(())
}

#[inline(never)]
fn prepare_add(call: &Value) -> Result<Value, String> {
    let CommonUpsertInputs {
        mut settings,
        allow_local,
        raw_command,
        raw_url,
        args_opt,
        auth_opt,
        env_opt,
        oauth_raw,
    } = parse_common_inputs(call)?;

    let label = clean_label(
        call.get("label")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    );
    if label.is_empty() {
        return Err("服务名称不能为空".into());
    }

    let raw_url = raw_url.unwrap_or_default();
    let args = args_opt.unwrap_or_default();
    let auth_headers = auth_opt.unwrap_or_default();
    let env_inputs = env_opt.unwrap_or_default();

    let stdio = raw_command
        .map(|cmd| normalize_stdio(cmd, &args))
        .transpose()?;
    if stdio.is_some() && (!raw_url.trim().is_empty() || !auth_headers.is_empty()) {
        return Err("stdio MCP 的 command 与 url/auth_headers 互斥".into());
    }
    if stdio.is_some() && oauth_raw.is_some_and(|o| opt_bool(o, "enabled")) {
        return Err("stdio MCP 不支持 OAuth 登录".into());
    }
    if stdio.is_none() && (!args.is_empty() || !env_inputs.is_empty()) {
        return Err("HTTP MCP 不能设置 args 或 env".into());
    }
    let url_host = if stdio.is_some() {
        None
    } else {
        if raw_url.trim().is_empty() {
            return Err("HTTP MCP 必须填写 url".into());
        }
        Some(parse_and_normalize_url(raw_url, allow_local)?)
    };

    let custom_id = opt_trimmed_str(call, "id");
    if let Some(custom) = custom_id
        && (!valid_server_id(custom) || custom == "." || custom == "..")
    {
        return Err(cat3(
            "服务 ID `",
            custom,
            "` 不合法：仅允许字母、数字与 - _ .",
        ));
    }

    let source = call
        .get("source")
        .filter(|v| !v.is_null())
        .cloned()
        .unwrap_or_else(|| jobj!("kind": "manual"));
    let reg_name = opt_trimmed_str(&source, "registry_name");

    if let Some((matched_id, msg)) = find_duplicate_server(
        &settings,
        custom_id,
        url_host.as_ref().map(|(u, _)| u.as_str()),
        reg_name,
        None,
    ) {
        return Ok(conflict_resp(&matched_id, msg));
    }

    let id = match custom_id {
        Some(custom) => {
            if id_exists_in_array(&settings, "servers", custom)
                || id_exists_in_array(&settings, "assignments", custom)
            {
                return Ok(conflict_resp(
                    custom,
                    cat3("MCP 服务 ID `", custom, "` 已存在，请在列表中直接编辑"),
                ));
            }
            custom.to_string()
        }
        None => generate_server_id(
            &label,
            url_host.as_ref().map_or("stdio", |(_, host)| host.as_str()),
            |cand| {
                id_exists_in_array(&settings, "servers", cand)
                    || id_exists_in_array(&settings, "assignments", cand)
            },
        ),
    };

    let empty_pools = BTreeSet::new();
    let mut used_pools = referenced_pools_in_settings(&settings, None);
    used_pools.extend(collect_string_set(call.get("existing_pools")));
    let pools_with_keys = collect_string_set(call.get("pools_with_keys"));

    let mut secret_ops = Vec::new();
    let mut orphan_pools = Vec::new();
    let mut record = jobj!(
        "id": id.as_str(),
        "label": label.as_str(),
        "source": source,
    );
    if let Some((ref url, _)) = url_host {
        set_field(&mut record, "url", Value::String(url.clone()));
    }
    if url_host.is_some() {
        apply_oauth_upsert(
            OAuthApplyCtx {
                server_id: &id,
                url_changed: false,
                used_pools: &mut used_pools,
                other_referenced: &empty_pools,
                secret_ops: &mut secret_ops,
                orphan_pools: &mut orphan_pools,
            },
            oauth_raw,
            &mut record,
        )?;
    }
    plan_and_apply_secret_group(
        SecretGroupCtx {
            is_env: false,
            server_id: &id,
            old_pairs: &[],
            pools_with_keys: &pools_with_keys,
            used_pools: &mut used_pools,
            other_referenced: &empty_pools,
            require_all: true,
            secret_ops: &mut secret_ops,
            orphan_pools: &mut orphan_pools,
        },
        auth_headers,
        &mut record,
    )?;
    if let Some((command, args)) = stdio {
        set_field(&mut record, "command", Value::String(command));
        set_field(&mut record, "args", strs_to_json(&args));
        plan_and_apply_secret_group(
            SecretGroupCtx {
                is_env: true,
                server_id: &id,
                old_pairs: &[],
                pools_with_keys: &pools_with_keys,
                used_pools: &mut used_pools,
                other_referenced: &empty_pools,
                require_all: true,
                secret_ops: &mut secret_ops,
                orphan_pools: &mut orphan_pools,
            },
            env_inputs,
            &mut record,
        )?;
    }

    if let Some(servers) = settings.get_mut("servers").and_then(Value::as_array_mut) {
        servers.push(record);
    }

    let mut agents = parse_string_array_opt(call.get("agents"), "agents")?.unwrap_or_default();
    agents.retain(|a| !a.trim().is_empty());
    sort_strings_dedup(&mut agents);
    let targets = if agents.is_empty() {
        Targets::Global
    } else {
        Targets::Specific { agents }
    };
    let load_mode = match opt_trimmed_str(call, "load_mode") {
        Some(m) if m.eq_ignore_ascii_case("static") => LoadMode::Static,
        _ => LoadMode::Dynamic,
    };
    let enabled = call.get("enabled").and_then(Value::as_bool).unwrap_or(true);
    if let Some(assignments) = settings
        .get_mut("assignments")
        .and_then(Value::as_array_mut)
    {
        assignments.push(assignment_to_json(&Assignment {
            id: id.clone(),
            label,
            enabled,
            targets,
            load_mode,
        }));
    }

    Ok(upsert_ok_resp(
        &id,
        url_host.is_none(),
        url_host.as_ref(),
        settings,
        secret_ops,
        orphan_pools,
    ))
}

#[inline(never)]
fn prepare_update(call: &Value) -> Result<Value, String> {
    let id = opt_trimmed_str(call, "id").ok_or_else(|| "缺少待更新的 MCP 服务 ID".to_string())?;
    let CommonUpsertInputs {
        mut settings,
        allow_local,
        raw_command,
        raw_url,
        args_opt,
        auth_opt,
        env_opt,
        oauth_raw,
    } = parse_common_inputs(call)?;

    if raw_command.is_some() && raw_url.is_some() {
        return Err("command 与 url 不能在同一次更新中同时设置".into());
    }
    let new_url_host = raw_url
        .map(|raw| parse_and_normalize_url(raw, allow_local))
        .transpose()?;

    if let Some((ref url, _)) = new_url_host
        && let Some((matched_id, msg)) =
            find_duplicate_server(&settings, None, Some(url), None, Some(id))
    {
        return Ok(conflict_resp(&matched_id, msg));
    }

    let other_referenced = referenced_pools_in_settings(&settings, Some(id));
    let mut used_pools = other_referenced.clone();
    used_pools.extend(collect_string_set(call.get("existing_pools")));
    let pools_with_keys = collect_string_set(call.get("pools_with_keys"));

    let Some(server_idx) = settings
        .get("servers")
        .and_then(Value::as_array)
        .and_then(|arr| {
            arr.iter()
                .position(|e| e.get("id").and_then(Value::as_str) == Some(id))
        })
    else {
        return Ok(not_found_resp(id));
    };

    let is_stdio = {
        let srv = &settings
            .get("servers")
            .and_then(Value::as_array)
            .expect("validated")[server_idx];
        srv.get("command").and_then(Value::as_str).is_some()
    };
    if is_stdio && (new_url_host.is_some() || auth_opt.is_some()) {
        return Err(
            "stdio MCP 不能设置 url 或 auth_headers；如需更换传输类型请删除后重新添加".into(),
        );
    }
    if is_stdio && oauth_raw.is_some_and(|o| opt_bool(o, "enabled")) {
        return Err("stdio MCP 不支持 OAuth 登录".into());
    }
    if !is_stdio && (raw_command.is_some() || args_opt.is_some() || env_opt.is_some()) {
        return Err("HTTP MCP 不能设置 command/args/env；如需更换传输类型请删除后重新添加".into());
    }

    let new_label = match call.get("label").and_then(Value::as_str) {
        Some(raw) => {
            let cleaned = clean_label(raw);
            if cleaned.is_empty() {
                return Err("服务名称不能为空".into());
            }
            Some(cleaned)
        }
        None => None,
    };

    let mut secret_ops = Vec::new();
    let mut orphan_pools = Vec::new();

    if let Some(inputs) = auth_opt {
        let srv = settings
            .get_mut("servers")
            .and_then(Value::as_array_mut)
            .and_then(|a| a.get_mut(server_idx))
            .expect("validated");
        let old_pairs: Vec<(String, String)> = resolved_header_refs(srv)
            .into_iter()
            .map(|h| (h.name, h.pool))
            .collect();
        plan_and_apply_secret_group(
            SecretGroupCtx {
                is_env: false,
                server_id: id,
                old_pairs: &old_pairs,
                pools_with_keys: &pools_with_keys,
                used_pools: &mut used_pools,
                other_referenced: &other_referenced,
                require_all: false,
                secret_ops: &mut secret_ops,
                orphan_pools: &mut orphan_pools,
            },
            inputs,
            srv,
        )?;
    }

    if is_stdio {
        let srv = settings
            .get_mut("servers")
            .and_then(Value::as_array_mut)
            .and_then(|a| a.get_mut(server_idx))
            .expect("validated");
        if let Some(cmd) = raw_command {
            let existing_args;
            let effective_args = match args_opt.as_deref() {
                Some(a) => a,
                None => {
                    existing_args = srv
                        .get("args")
                        .and_then(Value::as_array)
                        .map(|items| {
                            items
                                .iter()
                                .filter_map(Value::as_str)
                                .map(str::to_string)
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default();
                    &existing_args
                }
            };
            let (norm_cmd, norm_args) = normalize_stdio(cmd, effective_args)?;
            set_field(srv, "command", Value::String(norm_cmd));
            set_field(srv, "args", strs_to_json(&norm_args));
        } else if let Some(new_args) = args_opt {
            let existing_cmd = srv
                .get("command")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let (_, norm_args) = normalize_stdio(&existing_cmd, &new_args)?;
            set_field(srv, "args", strs_to_json(&norm_args));
        }

        if let Some(inputs) = env_opt {
            let old_pairs: Vec<(String, String)> = collect_env_refs(srv, true)
                .into_iter()
                .map(|e| (e.name, e.pool))
                .collect();
            plan_and_apply_secret_group(
                SecretGroupCtx {
                    is_env: true,
                    server_id: id,
                    old_pairs: &old_pairs,
                    pools_with_keys: &pools_with_keys,
                    used_pools: &mut used_pools,
                    other_referenced: &other_referenced,
                    require_all: false,
                    secret_ops: &mut secret_ops,
                    orphan_pools: &mut orphan_pools,
                },
                inputs,
                srv,
            )?;
        }
    }

    if let Some(label) = new_label {
        if let Some(srv) = settings
            .get_mut("servers")
            .and_then(Value::as_array_mut)
            .and_then(|a| a.get_mut(server_idx))
        {
            set_field(srv, "label", Value::String(label.clone()));
        }
        if let Some(assignments) = settings
            .get_mut("assignments")
            .and_then(Value::as_array_mut)
        {
            for item in assignments {
                if item.get("id").and_then(Value::as_str) == Some(id) {
                    set_field(item, "label", Value::String(label.clone()));
                }
            }
        }
    }

    let url_changed = if let Some((ref url, _)) = new_url_host
        && let Some(srv) = settings
            .get_mut("servers")
            .and_then(Value::as_array_mut)
            .and_then(|a| a.get_mut(server_idx))
    {
        let old_url = srv.get("url").and_then(Value::as_str).unwrap_or_default();
        let changed = normalize_mcp_url(url) != normalize_mcp_url(old_url);
        set_field(srv, "url", Value::String(url.clone()));
        changed
    } else {
        false
    };
    if !is_stdio
        && let Some(srv) = settings
            .get_mut("servers")
            .and_then(Value::as_array_mut)
            .and_then(|a| a.get_mut(server_idx))
    {
        apply_oauth_upsert(
            OAuthApplyCtx {
                server_id: id,
                url_changed,
                used_pools: &mut used_pools,
                other_referenced: &other_referenced,
                secret_ops: &mut secret_ops,
                orphan_pools: &mut orphan_pools,
            },
            oauth_raw,
            srv,
        )?;
    }
    if let Some(source) = call.get("source").filter(|v| v.is_object())
        && let Some(srv) = settings
            .get_mut("servers")
            .and_then(Value::as_array_mut)
            .and_then(|a| a.get_mut(server_idx))
    {
        set_field(srv, "source", source.clone());
    }

    Ok(upsert_ok_resp(
        id,
        is_stdio,
        new_url_host.as_ref(),
        settings,
        secret_ops,
        orphan_pools,
    ))
}

/// `ui-decl#invoke-action("mcp-server-prepare-upsert")` 实现。
pub fn prepare_upsert_action(call: &Value) -> Result<Value, String> {
    let mode = opt_trimmed_str(call, "mode").unwrap_or("add");
    match mode {
        "add" => prepare_add(call),
        "update" => prepare_update(call),
        other => Err(cat2("不支持的 MCP 服务写入模式 ", other)),
    }
}
