use serde_json::{Value, json};
use zenpie_plugin::guest::host;
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::wasm::oauth::{
    load_cached_oauth_json, mix_server_entropy as kit_mix_server_entropy,
    next_entropy_at as kit_next_entropy_at, oauth_flow_storage_key as flow_storage_key,
    save_cached_oauth_json, with_oauth_refresh_lock,
};
use zenpie_plugins_kit::wasm::{http, load_json, report_send_failure, save_json};
use zenpie_plugins_kit::{header, sha256_hex, str_of};

use super::{METADATA_TIMEOUT_MS, acquire_cred, pool_of, spec_of};
use crate::{
    CODING_PLAN_SCENE, OAuthLogin, OAuthPatCredParams, PollOutcome, Site, StoredCredential,
    ZCODE_APP_VERSION, ZCODE_ORIGIN, build_authorize_url, find_project_key_id, make_oauth_key_cred,
    make_oauth_pat_cred, parse_poll_data, parse_project_token, percent_encode, project_keys_url,
    resolve_oauth_method, select_personal_project, select_team_projects, strip_bearer,
    team_biz_headers, unwrap_biz_envelope,
};

const INITIAL_ENTROPY_SEED: &str = "zenpie-provider-glm-initial-seed";

fn next_entropy_at(now: u64, label: &str, extra: &str) -> [u8; 32] {
    kit_next_entropy_at(INITIAL_ENTROPY_SEED, now, label, extra)
}

fn mix_server_entropy(headers: &Value, salt: &str) {
    kit_mix_server_entropy(INITIAL_ENTROPY_SEED, headers, salt);
}

fn now_unix_secs(args: &Value) -> u64 {
    args.get("now-unix-secs")
        .and_then(Value::as_i64)
        .filter(|&n| n > 0)
        .map_or(0, |n| n as u64)
}

/// 走 ZCode 4.0 项目短期访问令牌接口（`POST .../api_keys/{id}/access_tokens`）签发 PAT。
fn mint_project_token(
    biz_root: &str,
    org: &str,
    project: &str,
    api_key_id: &str,
    biz_token: &str,
    extra_headers: &[Value],
) -> Result<String, PluginError> {
    let url = format!(
        "{}/{}/access_tokens",
        project_keys_url(biz_root, org, project),
        percent_encode(api_key_id),
    );
    let mut headers = vec![
        header("accept", "application/json"),
        header("content-type", "application/json"),
        header(
            "authorization",
            &format!("Bearer {}", strip_bearer(biz_token)),
        ),
    ];
    headers.extend(extra_headers.iter().cloned());
    let body = serde_json::to_vec(&json!({
        "clientType": "zcode",
        "clientVersion": ZCODE_APP_VERSION,
    }))
    .unwrap_or_default();
    let (status, _, raw) = http("POST", &url, headers, Some(&body), METADATA_TIMEOUT_MS)?;
    let data = unwrap_biz_envelope(status, &raw)?;
    parse_project_token(&data)
}

fn pat_seed_hash(
    biz_root: &str,
    org: &str,
    project: &str,
    api_key_id: &str,
    biz_token: &str,
) -> String {
    sha256_hex(format!("{biz_root}\0{org}\0{project}\0{api_key_id}\0{biz_token}").as_bytes())
}

fn load_cached_pat(pool: &str, key_id: &str, seed_hash: &str) -> Option<String> {
    load_cached_oauth_json(pool, key_id, seed_hash)
        .and_then(|v| v.get("token").and_then(Value::as_str).map(str::to_string))
        .filter(|s| !s.is_empty())
}

fn resolve_active_key(
    pool: &str,
    key_id: &str,
    cred: &StoredCredential,
    force_refresh: bool,
    now: u64,
) -> Result<String, PluginError> {
    match cred {
        StoredCredential::ApiKey(k) | StoredCredential::OAuthKey { api_key: k, .. } => {
            Ok(k.clone())
        }
        StoredCredential::OAuthPat {
            site,
            biz_root,
            org,
            project,
            api_key_id,
            biz_token,
            team,
        } => {
            let seed_hash = pat_seed_hash(biz_root, org, project, api_key_id, biz_token);
            let stale = load_cached_pat(pool, key_id, &seed_hash);
            if !force_refresh && let Some(cached) = stale {
                return Ok(cached);
            }
            with_oauth_refresh_lock(pool, key_id, now, |acquired| {
                let latest = load_cached_pat(pool, key_id, &seed_hash);
                if let Some(tok) = latest
                    && (!force_refresh || stale.as_deref() != Some(tok.as_str()))
                {
                    return Ok(tok);
                }
                if !acquired {
                    return Err(PluginError::new(
                        "timeout",
                        "等待 GLM PAT 刷新锁超时，请稍后重试",
                    ));
                }
                let extra = if *team {
                    team_biz_headers(*site, org, project)
                } else {
                    Vec::new()
                };
                let token =
                    mint_project_token(biz_root, org, project, api_key_id, biz_token, &extra)?;
                save_cached_oauth_json(pool, key_id, &seed_hash, json!({ "token": token }));
                Ok(token)
            })
        }
    }
}

/// 请求 ZCode / 智谱 / Z.ai 业务 JSON 接口并解包 `{code, msg, data}`。
fn biz_call(
    method: &str,
    url: &str,
    auth: Option<&str>,
    device: Option<&str>,
    extra_headers: &[Value],
    body: Option<&Value>,
) -> Result<(u16, Value, Value), PluginError> {
    let mut headers = vec![header("accept", "application/json")];
    if let Some(a) = auth {
        headers.push(header("authorization", a));
    }
    if let Some(d) = device {
        headers.push(header("X-Device-Mid", d));
    }
    headers.extend(extra_headers.iter().cloned());
    let bytes = body.map(|b| {
        headers.push(header("content-type", "application/json"));
        serde_json::to_vec(b).unwrap_or_default()
    });
    let (status, resp_headers, raw) =
        http(method, url, headers, bytes.as_deref(), METADATA_TIMEOUT_MS)?;
    let data = unwrap_biz_envelope(status, &raw)?;
    Ok((status, resp_headers, data))
}

/// 查找或创建项目密钥并读取明文；遇到 `403 CopyRefused` 时返回 `Ok(Err(api_key_id))` 触发 PAT 降级。
fn fetch_or_mint_project_key(
    biz_root: &str,
    org: &str,
    project: &str,
    auth: &str,
    extra_headers: &[Value],
    want_name: &str,
    want_key_type: Option<u64>,
) -> Result<Result<String, String>, PluginError> {
    let keys_url = project_keys_url(biz_root, org, project);
    let (_, _, list) = biz_call("GET", &keys_url, Some(auth), None, extra_headers, None)?;
    let api_key_id = match find_project_key_id(&list, want_name, want_key_type) {
        Some(id) => id,
        None => {
            let mut create_body = json!({
                "name": want_name,
                "usageScene": CODING_PLAN_SCENE,
            });
            if let Some(kt) = want_key_type {
                create_body["keyType"] = json!(kt);
            }
            let (_, _, created) = biz_call(
                "POST",
                &keys_url,
                Some(auth),
                None,
                extra_headers,
                Some(&create_body),
            )?;
            created
                .get("apiKey")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .ok_or_else(|| PluginError::internal("创建 GLM 项目 API Key 未返回 apiKey"))?
        }
    };

    let copy_url = format!("{keys_url}/copy/{}", percent_encode(&api_key_id));
    let mut copy_headers = vec![
        header("accept", "application/json"),
        header("authorization", auth),
    ];
    copy_headers.extend(extra_headers.iter().cloned());
    let (copy_status, _, copy_raw) =
        http("GET", &copy_url, copy_headers, None, METADATA_TIMEOUT_MS)?;
    if copy_status == 403 {
        // BigModel 403「请求地址不允许访问」→ 切换 ZCode 4.0 短期 PAT 模式
        return Ok(Err(api_key_id));
    }
    let copy_data = unwrap_biz_envelope(copy_status, &copy_raw)?;
    let secret = copy_data
        .get("secretKey")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    if secret.is_empty() {
        if want_key_type.is_some() {
            return Ok(Ok(api_key_id));
        }
        return Err(PluginError::internal("读取 GLM API Key 缺少 secretKey"));
    }
    Ok(Ok(format!("{api_key_id}.{secret}")))
}

fn query_active_plan_name(site: Site, api_key: &str) -> Option<String> {
    let url = format!("{}/api/biz/subscription/list", site.api_origin());
    let (_, _, data) = biz_call("GET", &url, Some(api_key), None, &[], None).ok()?;
    data.as_array()?.iter().find_map(|sub| {
        let valid = sub
            .get("status")
            .and_then(Value::as_str)
            .is_some_and(|s| s.eq_ignore_ascii_case("VALID"));
        valid
            .then(|| sub.get("productName").and_then(Value::as_str))
            .flatten()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    })
}

/// 尝试在团队项目里找到已生效且有席位的 Coding Plan 并签发凭据。
fn try_team_signin(
    site: Site,
    biz_auth: &str,
    info: &Value,
    account: &str,
    device: &str,
) -> Result<Option<Value>, PluginError> {
    let biz_root = site.biz_origin();
    let projects = select_team_projects(info);
    if projects.is_empty() {
        return Ok(None);
    }
    let mut last_reason = String::new();
    for proj in projects {
        let hdrs = team_biz_headers(site, &proj.org_id, &proj.project_id);
        let detail_url = format!("{biz_root}/api/biz/team/subscribe/product/querySubscribeDetail");
        let detail = match biz_call("GET", &detail_url, Some(biz_auth), None, &hdrs, None) {
            Ok((_, _, d)) => d,
            Err(e) => {
                last_reason = e.message;
                continue;
            }
        };
        let status = detail
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let grant = detail
            .get("memberGrantStatus")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let has_sub = detail.get("hasSubscription") != Some(&Value::Bool(false));
        if !(has_sub
            && status.eq_ignore_ascii_case("EFFECTIVE")
            && grant.eq_ignore_ascii_case("VALID"))
        {
            if last_reason.is_empty()
                && status.eq_ignore_ascii_case("EFFECTIVE")
                && grant.eq_ignore_ascii_case("UNASSIGNED")
            {
                last_reason = "该账号所在团队有 GLM Coding Plan，但尚未分配席位".into();
            } else if last_reason.is_empty() && status.eq_ignore_ascii_case("EXPIRED") {
                last_reason = "所在团队的 GLM Coding Plan 已过期".into();
            }
            continue;
        }
        let plan_name = detail
            .get("productName")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("GLM Coding Team");
        match fetch_or_mint_project_key(
            biz_root,
            &proj.org_id,
            &proj.project_id,
            biz_auth,
            &hdrs,
            "zcode-team-api-key",
            Some(2),
        )? {
            Ok(key) => {
                return Ok(Some(make_oauth_key_cred(
                    site,
                    &key,
                    account,
                    Some(plan_name),
                    device,
                    true,
                )));
            }
            Err(api_key_id) => {
                let _ = mint_project_token(
                    biz_root,
                    &proj.org_id,
                    &proj.project_id,
                    &api_key_id,
                    biz_auth,
                    &hdrs,
                )?;
                return Ok(Some(make_oauth_pat_cred(&OAuthPatCredParams {
                    site,
                    biz_root,
                    org: &proj.org_id,
                    project: &proj.project_id,
                    api_key_id: &api_key_id,
                    biz_token: biz_auth,
                    account,
                    plan: Some(plan_name),
                    device,
                    team: true,
                })));
            }
        }
    }
    if !last_reason.is_empty() {
        return Err(PluginError::new("needs-reauth", last_reason));
    }
    Ok(None)
}

pub fn authorize(args: Value) -> Option<Value> {
    result((|| {
        let spec = spec_of(&args)?;
        let method = str_of(&args, "method");
        let now = now_unix_secs(&args);
        let (login, on_team) = resolve_oauth_method(spec, method)?;
        let poll_hex = zenpie_plugins_kit::hex_lower(&next_entropy_at(
            now,
            "poll",
            &format!("{}:{}", spec.id, method),
        ));
        let poll_auth = format!("Bearer {poll_hex}");
        let device =
            zenpie_plugins_kit::uuid_v4_from_seed(&next_entropy_at(now, "device", login.as_str()));
        let (_, resp_headers, data) = biz_call(
            "POST",
            &format!("{ZCODE_ORIGIN}/api/v1/oauth/cli/init"),
            Some(&poll_auth),
            Some(&device),
            &[],
            Some(&json!({ "provider": login.as_str() })),
        )?;
        let flow_id = data
            .get("flow_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| PluginError::internal("ZCode OAuth init 响应缺少 flow_id"))?;
        let raw_url = data
            .get("authorize_url")
            .and_then(Value::as_str)
            .ok_or_else(|| PluginError::internal("ZCode OAuth init 响应缺少 authorize_url"))?;
        let verification_uri = build_authorize_url(raw_url, login)?;
        mix_server_entropy(&resp_headers, flow_id);

        let flow_key = flow_storage_key(flow_id);
        save_json(
            &flow_key,
            &json!({
                "poll": poll_auth,
                "device": device,
                "login": login.as_str(),
                "site": login.site().as_str(),
                "on_team": on_team,
            }),
        )?;
        let interval = data
            .get("poll_interval_sec")
            .and_then(Value::as_u64)
            .unwrap_or(2)
            .max(1);
        let expires_at = data.get("expires_at").and_then(Value::as_u64).unwrap_or(0);
        Ok(json!({
            "auth_id": flow_id,
            "verification_uri": verification_uri,
            "interval": interval,
            "expires_at": expires_at,
            "login": login.as_str(),
            "site": login.site().as_str(),
            "instructions": format!(
                "请在浏览器打开链接登录 {}（{}），完成后宿主会自动拉取凭据。",
                login.label(),
                login.login_host()
            ),
        }))
    })())
}

pub fn finish(args: Value) -> Option<Value> {
    result((|| {
        let spec = spec_of(&args)?;
        if !spec.supports_oauth() {
            return Err(PluginError::unsupported(
                "按量付费 provider 不支持 OAuth 登录，请直接使用 API Key",
            ));
        }
        let auth_id = str_of(&args, "auth-id").trim();
        if auth_id.is_empty() {
            return Err(PluginError::invalid_input("缺少 auth-id"));
        }
        let flow_key = flow_storage_key(auth_id);
        let flow = load_json(&flow_key);
        let poll_auth = flow
            .get("poll")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                PluginError::new(
                    "state-mismatch",
                    "找不到对应的 OAuth 授权流程，请重新发起登录",
                )
            })?;
        let device = flow
            .get("device")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let login = flow
            .get("login")
            .and_then(Value::as_str)
            .and_then(OAuthLogin::parse)
            .ok_or_else(|| PluginError::new("state-mismatch", "OAuth 流程状态已损坏"))?;
        if login.site() != spec.site {
            return Err(PluginError::new(
                "state-mismatch",
                "OAuth 授权流程的站点与目标 provider 不匹配",
            ));
        }
        let on_team = flow
            .get("on_team")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let poll_url = format!(
            "{ZCODE_ORIGIN}/api/v1/oauth/cli/poll/{}",
            percent_encode(auth_id)
        );
        let (_, _, data) = biz_call("GET", &poll_url, Some(poll_auth), Some(device), &[], None)?;
        let outcome = match parse_poll_data(login, &data) {
            Ok(o) => o,
            Err(e) => {
                let _ = host::storage_delete(&flow_key);
                return Err(e);
            }
        };
        let (oauth_token, account) = match outcome {
            PollOutcome::Pending => {
                return Err(PluginError::new("refused", "authorization_pending"));
            }
            PollOutcome::Declined => {
                let _ = host::storage_delete(&flow_key);
                return Err(PluginError::new(
                    "needs-reauth",
                    format!("{} 登录已被取消或拒绝", login.label()),
                ));
            }
            PollOutcome::Expired => {
                let _ = host::storage_delete(&flow_key);
                return Err(PluginError::new(
                    "auth-expired",
                    "OAuth 登录已过期，请重新发起",
                ));
            }
            PollOutcome::Ready {
                oauth_token,
                account,
            } => (oauth_token, account),
        };

        let site = login.site();
        let biz_root = site.biz_origin();
        // Z.ai 需先把 OAuth access_token 换成业务令牌；BigModel 直接使用令牌
        let biz_auth = match site {
            Site::BigModel => oauth_token,
            Site::Zai => {
                let (_, _, login_data) = biz_call(
                    "POST",
                    &format!("{biz_root}/api/auth/z/login"),
                    None,
                    None,
                    &[],
                    Some(&json!({ "token": oauth_token })),
                )?;
                let biz_tok = login_data
                    .get("access_token")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        PluginError::internal("Z.ai 业务令牌交换响应缺少 access_token")
                    })?;
                format!("Bearer {biz_tok}")
            }
        };

        let (_, _, info) = biz_call(
            "GET",
            &format!("{biz_root}/api/biz/customer/getCustomerInfo"),
            Some(&biz_auth),
            None,
            &[],
            None,
        )?;

        if on_team {
            let team_cred =
                try_team_signin(site, &biz_auth, &info, &account, device)?.ok_or_else(|| {
                    PluginError::new(
                        "needs-reauth",
                        format!(
                            "该 {} 账号没有可用的团队 GLM Coding Plan 席位",
                            site.label()
                        ),
                    )
                })?;
            let _ = host::storage_delete(&flow_key);
            return Ok(team_cred);
        }

        // 优先个人默认项目；个人无 Coding Plan 时尝试团队席位回退
        let mut personal_cred: Option<Value> = None;
        let mut personal_has_plan = false;
        if let Some(proj) = select_personal_project(&info) {
            match fetch_or_mint_project_key(
                biz_root,
                &proj.org_id,
                &proj.project_id,
                &biz_auth,
                &[],
                "zcode-api-key",
                None,
            )? {
                Ok(api_key) => {
                    let plan_name = query_active_plan_name(site, &api_key);
                    personal_has_plan = plan_name.is_some();
                    personal_cred = Some(make_oauth_key_cred(
                        site,
                        &api_key,
                        &account,
                        plan_name.as_deref(),
                        device,
                        false,
                    ));
                }
                Err(api_key_id) => {
                    let pat = mint_project_token(
                        biz_root,
                        &proj.org_id,
                        &proj.project_id,
                        &api_key_id,
                        &biz_auth,
                        &[],
                    )?;
                    let plan_name = query_active_plan_name(site, &pat);
                    personal_has_plan = plan_name.is_some();
                    personal_cred = Some(make_oauth_pat_cred(&OAuthPatCredParams {
                        site,
                        biz_root,
                        org: &proj.org_id,
                        project: &proj.project_id,
                        api_key_id: &api_key_id,
                        biz_token: &biz_auth,
                        account: &account,
                        plan: plan_name.as_deref(),
                        device,
                        team: false,
                    }));
                }
            }
        }

        let final_cred = if personal_has_plan {
            personal_cred.expect("personal_cred present")
        } else if let Ok(Some(team_cred)) =
            try_team_signin(site, &biz_auth, &info, &account, device)
        {
            team_cred
        } else if let Some(cred) = personal_cred {
            cred
        } else {
            let _ = host::storage_delete(&flow_key);
            return Err(PluginError::new(
                "needs-reauth",
                format!("该 {} 账号下没有可用于签发 API Key 的项目", site.label()),
            ));
        };

        let _ = host::storage_delete(&flow_key);
        Ok(final_cred)
    })())
}

pub(super) fn resolve_key_or_report(
    pool: &str,
    key_id: &str,
    cred: &StoredCredential,
    force_refresh: bool,
    now: u64,
) -> Result<String, PluginError> {
    resolve_active_key(pool, key_id, cred, force_refresh, now).inspect_err(|e| {
        if e.code == "unauthorized" || e.code == "needs-reauth" {
            host::keypool_report(pool, key_id, "unauthorized", None);
        } else {
            report_send_failure(pool, key_id, e);
        }
    })
}

pub fn refresh(args: Value) -> Option<Value> {
    result((|| {
        let spec = spec_of(&args)?;
        let now = now_unix_secs(&args);
        let cred_arg = &args["cred"];
        let (pool_lease, cred) = if cred_arg.is_object() && cred_arg.get("auth_type").is_some() {
            let raw = serde_json::to_string(cred_arg)
                .map_err(|_| PluginError::invalid_input("GLM 凭据 JSON 序列化失败"))?;
            (None, crate::parse_stored_credential(spec, &raw)?)
        } else if let Some(raw) = cred_arg.get("secret").and_then(Value::as_str) {
            (None, crate::parse_stored_credential(spec, raw)?)
        } else {
            let pool = pool_of(spec, &args);
            let (key_id, cred) = acquire_cred(spec, &pool)?;
            (Some((pool, key_id)), cred)
        };
        match &cred {
            StoredCredential::OAuthPat {
                site,
                biz_root,
                org,
                project,
                api_key_id,
                biz_token,
                team,
            } => {
                if let Some((pool, key_id)) = &pool_lease {
                    let _ = resolve_key_or_report(pool, key_id, &cred, true, now)?;
                    host::keypool_report(pool, key_id, "ok", None);
                } else {
                    let extra = if *team {
                        team_biz_headers(*site, org, project)
                    } else {
                        Vec::new()
                    };
                    let _ =
                        mint_project_token(biz_root, org, project, api_key_id, biz_token, &extra)?;
                }
                Ok(json!({ "refreshed": true, "mode": "oauth_pat" }))
            }
            StoredCredential::OAuthKey { .. } => {
                if let Some((pool, key_id)) = &pool_lease {
                    host::keypool_report(pool, key_id, "ok", None);
                }
                Ok(json!({ "refreshed": false, "mode": "oauth_key" }))
            }
            StoredCredential::ApiKey(_) => {
                if let Some((pool, key_id)) = &pool_lease {
                    host::keypool_report(pool, key_id, "ok", None);
                }
                Ok(json!({ "refreshed": false, "mode": "api_key" }))
            }
        }
    })())
}
