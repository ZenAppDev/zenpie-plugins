//! `provider-siliconflow`：SiliconFlow 硅基流动供应商插件（`provider` 多例槽位）。
//!
//! 同时导出国内站（`siliconflow-cn` / `api.siliconflow.cn`）与国际站
//! （`siliconflow-global` / `api.siliconflow.com`），支持 Chat / Embeddings / Rerank
//! 零拷贝直通、实时模型目录及 `/v1/user/info` 余额与接口下线兼容处理。

use serde_json::{Value, json};
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::{
    EMBEDDINGS_PATH, RERANK_PATH, extract_model_protocols_and_apis, header, without_headers,
};

pub use zenpie_plugins_kit::STRIPPED_HEADERS;

/// 国内站 provider ID。
pub const CN_PROVIDER_ID: &str = "siliconflow-cn";
/// 国际站 provider ID。
pub const GLOBAL_PROVIDER_ID: &str = "siliconflow-global";
/// 国内站 API 主机。
pub const CN_HOST: &str = "api.siliconflow.cn";
/// 国际站 API 主机。
pub const GLOBAL_HOST: &str = "api.siliconflow.com";
/// 国内站控制台地址。
pub const CN_CONSOLE_URL: &str = "https://cloud.siliconflow.cn";
/// 国际站控制台地址。
pub const GLOBAL_CONSOLE_URL: &str = "https://cloud.siliconflow.com";
/// SiliconFlow 用户信息接口已下线错误码。
pub const RETIRED_USER_INFO_CODE: i64 = 20092;
/// 缺省对话协议列表。
pub const PROTOCOLS: [&str; 1] = ["openai"];

/// SiliconFlow 站点定义。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Site {
    /// 国内站（`api.siliconflow.cn`）。
    Cn,
    /// 国际站（`api.siliconflow.com`）。
    Global,
}

impl Site {
    /// provider ID 与缺省 KeyPool 名称。
    pub const fn id(self) -> &'static str {
        match self {
            Self::Cn => CN_PROVIDER_ID,
            Self::Global => GLOBAL_PROVIDER_ID,
        }
    }

    /// 界面展示名称。
    pub const fn label(self) -> &'static str {
        match self {
            Self::Cn => "SiliconFlow (CN)",
            Self::Global => "SiliconFlow (Global)",
        }
    }

    /// 官方 API 域名。
    pub const fn host(self) -> &'static str {
        match self {
            Self::Cn => CN_HOST,
            Self::Global => GLOBAL_HOST,
        }
    }

    /// 官方控制台地址。
    pub const fn console_url(self) -> &'static str {
        match self {
            Self::Cn => CN_CONSOLE_URL,
            Self::Global => GLOBAL_CONSOLE_URL,
        }
    }

    /// 账户结算货币代码。
    pub const fn currency(self) -> &'static str {
        match self {
            Self::Cn => "CNY",
            Self::Global => "USD",
        }
    }

    /// 余额展示货币符号。
    pub const fn sign(self) -> &'static str {
        match self {
            Self::Cn => "¥",
            Self::Global => "$",
        }
    }

    /// 模型列表接口地址。
    pub fn models_url(self) -> String {
        format!("https://{}/v1/models", self.host())
    }

    /// 用户余额信息接口地址。
    pub fn user_info_url(self) -> String {
        format!("https://{}/v1/user/info", self.host())
    }
}

/// 根据 `provider-id` 解析目标站点。
pub fn resolve_site(provider_id: &str) -> Result<Site, PluginError> {
    match provider_id.trim() {
        CN_PROVIDER_ID => Ok(Site::Cn),
        GLOBAL_PROVIDER_ID => Ok(Site::Global),
        other => Err(PluginError::invalid_input(format!(
            "provider-siliconflow 不支持 `{other}`（可用：{CN_PROVIDER_ID}、{GLOBAL_PROVIDER_ID}）"
        ))),
    }
}

/// 网关路径 → SiliconFlow 上游 URL。
pub fn upstream_url(site: Site, gateway_path: &str) -> Option<String> {
    if gateway_path.contains('#') {
        return None;
    }
    let path = gateway_path.split('?').next().unwrap_or(gateway_path);
    let suffix = match path {
        "/v1/chat/completions" => "/v1/chat/completions",
        p if p == EMBEDDINGS_PATH => "/v1/embeddings",
        p if p == RERANK_PATH => "/v1/rerank",
        _ => return None,
    };
    Some(format!("https://{}{suffix}", site.host()))
}

/// 组装转发给 SiliconFlow 的请求头（剥离客户端凭据与逐跳头，保留原生 `User-Agent`）。
pub fn auth_headers(client_headers: &Value, api_key: &str) -> Vec<Value> {
    let mut headers = without_headers(client_headers, STRIPPED_HEADERS);
    headers.push(header("authorization", &format!("Bearer {api_key}")));
    headers
}

/// 校验 API Key 非空且不含空白或控制字符。
pub fn check_key(secret: &str) -> Result<String, PluginError> {
    let key = secret.trim();
    if key.is_empty() || key.bytes().any(|b| b <= 0x20 || b == 0x7f) {
        return Err(PluginError::new(
            "unauthorized",
            "SiliconFlow API Key 格式无效（不能为空或包含空白字符）",
        ));
    }
    Ok(key.to_string())
}

/// 解析模型白名单设置。
pub fn parse_allowlist(settings_val: &Value) -> Option<Vec<String>> {
    let arr = settings_val.get("models").and_then(Value::as_array)?;
    let list: Vec<String> = arr
        .iter()
        .filter_map(Value::as_str)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    (!list.is_empty()).then_some(list)
}

fn infer_sf_passthrough(obj: &serde_json::Map<String, Value>) -> Option<&'static str> {
    for key in ["sub_type", "type"] {
        if let Some(raw) = obj.get(key).and_then(Value::as_str) {
            let lower = raw.trim().to_ascii_lowercase();
            if lower.contains("rerank") {
                return Some("rerank");
            }
            if lower.contains("embed") {
                return Some("embeddings");
            }
        }
    }
    None
}

/// 解析 SiliconFlow `/v1/models` 目录为 ZenPie 模型清单。
pub fn parse_models(body: &Value, allowlist: Option<&[String]>) -> Vec<Value> {
    let Some(data) = body.get("data").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in data {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let Some(id) = obj
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        if let Some(allow) = allowlist
            && !allow.iter().any(|a| a == id)
        {
            continue;
        }
        let (mut protocols, mut supported_apis) = extract_model_protocols_and_apis(id, obj);
        if protocols.is_empty()
            && let Some(pt) = infer_sf_passthrough(obj)
        {
            protocols.push(pt.to_string());
            if supported_apis.is_empty() {
                supported_apis.push(pt.to_string());
            }
        }
        let is_passthrough = !protocols.is_empty()
            && protocols
                .iter()
                .all(|p| matches!(p.as_str(), "embeddings" | "rerank"));
        if is_passthrough {
            let mut entry = json!({
                "id": id,
                "name": obj.get("name").and_then(Value::as_str).unwrap_or(id),
                "protocols": protocols,
            });
            if !supported_apis.is_empty() {
                entry["supported_apis"] = json!(supported_apis);
            }
            out.push(entry);
            continue;
        }
        if protocols.is_empty() {
            protocols = PROTOCOLS.iter().map(|p| (*p).to_string()).collect();
        }
        if supported_apis.is_empty() {
            supported_apis.push("chat.completions".to_string());
        }
        let lower = id.to_ascii_lowercase();
        let is_reasoning =
            lower.contains("-r1") || lower.contains("thinking") || lower.contains("qwq");
        let supports_images = lower.contains("-vl") || lower.contains("vision");
        out.push(json!({
            "id": id,
            "name": obj.get("name").and_then(Value::as_str).unwrap_or(id),
            "protocols": protocols,
            "supported_apis": supported_apis,
            "capabilities": {
                "reasoning": is_reasoning,
                "supports_images": supports_images,
                "tool_call": true,
            },
        }));
    }
    out
}

fn parse_finite_number(v: Option<&Value>) -> Option<f64> {
    let n = match v? {
        Value::Number(num) => num.as_f64()?,
        Value::String(s) => s.trim().parse::<f64>().ok()?,
        _ => return None,
    };
    n.is_finite().then_some(n)
}

fn extract_code(v: &Value) -> Option<i64> {
    match v.get("code")? {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.trim().parse::<i64>().ok(),
        _ => None,
    }
}

/// SiliconFlow `/v1/user/info` 响应分类结果。
#[derive(Debug, Clone, PartialEq)]
pub enum QuotaParseOutcome {
    /// 正常解析的 `ProviderQuotaSnapshot` JSON。
    Snapshot(Value),
    /// 接口已下线（HTTP 410 或 `code == 20092`），Key 仍健康。
    Retired(String),
    /// 上游返回 HTTP 错误（需按状态码回报 KeyPool）。
    HttpError(u16, Option<String>),
}

/// 解析 SiliconFlow `/v1/user/info` 响应为统一快照或下线提示（纯函数）。
pub fn parse_user_info_quota(site: Site, status: u16, body: &[u8]) -> QuotaParseOutcome {
    let json_body: Option<Value> = serde_json::from_slice(body).ok();
    let code = json_body.as_ref().and_then(extract_code);
    if status == 410 || code == Some(RETIRED_USER_INFO_CODE) {
        let msg = format!(
            "{} 的 `/v1/user/info` 余额查询接口已下线，请前往 SiliconFlow 控制台查看余额与账单：{}",
            site.label(),
            site.console_url()
        );
        return QuotaParseOutcome::Retired(msg);
    }
    if status >= 400 {
        let detail = json_body
            .as_ref()
            .and_then(|v| v.get("message"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        return QuotaParseOutcome::HttpError(status, detail);
    }
    let Some(v) = json_body else {
        return QuotaParseOutcome::HttpError(502, Some("响应不是合法 JSON".to_string()));
    };
    if v.get("status").and_then(Value::as_bool) == Some(false) {
        let detail = v
            .get("message")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("上游业务状态异常");
        return QuotaParseOutcome::HttpError(502, Some(detail.to_string()));
    }
    let data = v.get("data").unwrap_or(&v);
    let Some(total) = parse_finite_number(data.get("totalBalance")) else {
        return QuotaParseOutcome::HttpError(
            502,
            Some("SiliconFlow 用户信息响应缺少 data.totalBalance".to_string()),
        );
    };
    let top_up = parse_finite_number(data.get("chargeBalance"));
    let bonus = parse_finite_number(data.get("balance"));
    let display = if total < 0.0 {
        format!("-{}{:.2}", site.sign(), -total)
    } else {
        format!("{}{:.2}", site.sign(), total)
    };
    let healthy = total >= 0.0;
    let mut snap = json!({
        "plan": site.id(),
        "label": site.label(),
        "currency": site.currency(),
        "balance": total,
        "display": display,
        "top_up": top_up,
        "bonus": bonus,
        "healthy": healthy,
        "windows": [],
    });
    if !healthy {
        snap["warning"] = json!(format!(
            "{} 账户余额不足，请前往控制台充值：{}",
            site.label(),
            site.console_url()
        ));
    }
    QuotaParseOutcome::Snapshot(snap)
}

/// 声明式设置页（`zenpie-decl 1.1`）。
pub fn describe(settings_val: &Value) -> Value {
    let allowlist_count = parse_allowlist(settings_val).map_or(0, |l| l.len());
    let filter_summary = if allowlist_count == 0 {
        "全部模型".to_string()
    } else {
        format!("白名单 {allowlist_count} 个")
    };
    json!({
        "layout": "form_settings",
        "nodes": [
            {"type": "section", "title": "SiliconFlow 站点与接口映射", "children": [
                {"type": "table", "columns": ["渠道 ID", "网关路径", "上游地址"], "rows": [
                    [CN_PROVIDER_ID, "/v1/chat/completions", "https://api.siliconflow.cn/v1/chat/completions"],
                    [CN_PROVIDER_ID, EMBEDDINGS_PATH, "https://api.siliconflow.cn/v1/embeddings"],
                    [CN_PROVIDER_ID, RERANK_PATH, "https://api.siliconflow.cn/v1/rerank"],
                    [GLOBAL_PROVIDER_ID, "/v1/chat/completions", "https://api.siliconflow.com/v1/chat/completions"],
                    [GLOBAL_PROVIDER_ID, EMBEDDINGS_PATH, "https://api.siliconflow.com/v1/embeddings"],
                    [GLOBAL_PROVIDER_ID, RERANK_PATH, "https://api.siliconflow.com/v1/rerank"]
                ]},
                {"type": "form", "children": [
                    {"type": "link", "label": "SiliconFlow 国内站控制台（cloud.siliconflow.cn）", "url": CN_CONSOLE_URL},
                    {"type": "link", "label": "SiliconFlow 国际站控制台（cloud.siliconflow.com）", "url": GLOBAL_CONSOLE_URL}
                ]}
            ]}
        ],
        "config_schema": {
            "title": "SiliconFlow 密钥与设置",
            "description": "分别配置 SiliconFlow 国内站与国际站 API 密钥（加密保存在本机密钥库中）。",
            "module": "default",
            "fields": [
                {
                    "key": "cn_api_key",
                    "label": "SiliconFlow 国内站密钥（CN）",
                    "description": "在 cloud.siliconflow.cn 创建的 API 密钥。",
                    "group": "密钥配置",
                    "kind": { "type": "secret", "pool": CN_PROVIDER_ID },
                    "placeholder": "sk-..."
                },
                {
                    "key": "global_api_key",
                    "label": "SiliconFlow 国际站密钥（Global）",
                    "description": "在 cloud.siliconflow.com 创建的 API 密钥。",
                    "group": "密钥配置",
                    "kind": { "type": "secret", "pool": GLOBAL_PROVIDER_ID },
                    "placeholder": "sk-..."
                },
                {
                    "key": "models",
                    "label": "模型白名单",
                    "description": "可选：仅展示指定的模型 ID（留空则展示全部可用模型）。",
                    "group": "模型筛选",
                    "kind": { "type": "string_list" },
                    "advanced": true
                }
            ]
        },
        "actions": [
            {
                "id": "test_connection",
                "label": "测试连接",
                "description": "使用已保存的 API 密钥请求 SiliconFlow 模型列表。",
                "style": "default"
            }
        ],
        "status": {
            "summary": format!("SiliconFlow 已就绪 · 支持 CN 与 Global · {filter_summary}"),
            "tone": "ok",
            "items": [
                { "label": "国内站域名", "value": CN_HOST, "tone": "ok", "mono": true },
                { "label": "国际站域名", "value": GLOBAL_HOST, "tone": "ok", "mono": true },
                { "label": "支持接口", "value": "Chat · Embeddings · Rerank", "tone": "neutral", "mono": false }
            ],
            "notices": []
        }
    })
}

zenpie_plugin::abi_section!("provider-plugin");
zenpie_plugin::export!("provider", "list-providers", list_providers);
zenpie_plugin::export!("provider", "authorize", api_key_only);
zenpie_plugin::export!("provider", "finish", api_key_only);
zenpie_plugin::export!("provider", "refresh", api_key_only);
zenpie_plugin::export!("provider", "models", models);
zenpie_plugin::export!("provider", "call", call);
zenpie_plugin::export!("provider", "quota", quota);
zenpie_plugin::export!("ui-decl", "describe", ui_describe);
zenpie_plugin::export!("ui-decl", "render-view", ui_describe);
zenpie_plugin::export!("ui-decl", "invoke-action", ui_invoke_action);

fn api_key_only(_: Value) -> Option<Value> {
    result(Err(PluginError::unsupported(
        "SiliconFlow 仅支持通过 API 密钥接入，请在设置页中配置密钥",
    )))
}

fn list_providers(_: Value) -> Option<Value> {
    result(Ok(json!([
        {
            "id": CN_PROVIDER_ID,
            "name": Site::Cn.label(),
            "kind": "siliconflow",
            "protocols": PROTOCOLS,
            "auth": ["api_key"],
            "quota_supported": true,
        },
        {
            "id": GLOBAL_PROVIDER_ID,
            "name": Site::Global.label(),
            "kind": "siliconflow",
            "protocols": PROTOCOLS,
            "auth": ["api_key"],
            "quota_supported": true,
        }
    ])))
}

#[cfg(target_arch = "wasm32")]
mod wasm {
    use super::*;
    use zenpie_plugin::guest::host;
    use zenpie_plugins_kit::{
        key_outcome, retry_after_ms, str_of,
        wasm::{acquire_key, bearer_json_headers, http, report_send_failure, settings},
    };

    const METADATA_TIMEOUT_MS: u32 = 15_000;
    const CALL_TIMEOUT_MS: u64 = 600_000;

    fn pool_of(args: &Value, site: Site) -> String {
        let pool = str_of(&args["cred"], "pool");
        if pool.is_empty() {
            site.id().to_string()
        } else {
            pool.to_string()
        }
    }

    fn acquire_valid(pool: &str) -> Result<(String, String), PluginError> {
        let (key_id, secret) = acquire_key(pool)?;
        match check_key(&secret) {
            Ok(key) => Ok((key_id, key)),
            Err(e) => {
                host::keypool_report(pool, &key_id, "unauthorized", None);
                Err(e)
            }
        }
    }

    pub fn models(args: Value) -> Option<Value> {
        result((|| {
            let site = resolve_site(str_of(&args, "provider-id"))?;
            let cfg = settings("default");
            let allowlist = parse_allowlist(&cfg);
            let pool = pool_of(&args, site);
            let (key_id, key) = acquire_valid(&pool)?;
            let (status, headers, body) = match http(
                "GET",
                &site.models_url(),
                bearer_json_headers(&key),
                None,
                METADATA_TIMEOUT_MS,
            ) {
                Ok(r) => r,
                Err(e) => {
                    report_send_failure(&pool, &key_id, &e);
                    return Err(e);
                }
            };
            let (outcome, retry) = key_outcome(status, retry_after_ms(&headers));
            host::keypool_report(&pool, &key_id, outcome, retry);
            if status >= 400 {
                return Err(match outcome {
                    "unauthorized" => {
                        PluginError::new("unauthorized", format!("{} 返回 {status}", site.label()))
                    }
                    "rate-limited" => {
                        PluginError::quota_exhausted(format!("{} 限流", site.label()), retry)
                    }
                    _ => PluginError::internal(format!(
                        "获取 {} 模型列表失败：HTTP {status}",
                        site.label()
                    )),
                });
            }
            let v: Value = serde_json::from_slice(&body)
                .map_err(|_| PluginError::internal("SiliconFlow 模型列表不是合法 JSON"))?;
            Ok(Value::Array(parse_models(&v, allowlist.as_deref())))
        })())
    }

    pub fn call(args: Value) -> Option<Value> {
        result((|| {
            let site = resolve_site(str_of(&args, "provider-id"))?;
            let req = &args["req"];
            let method = req.get("method").and_then(Value::as_str).unwrap_or("POST");
            if !method.eq_ignore_ascii_case("POST") {
                return Err(PluginError::invalid_input(format!(
                    "provider-siliconflow 推理接口只支持 POST，收到 `{method}`"
                )));
            }
            let gateway_path = str_of(req, "url");
            let url = upstream_url(site, gateway_path).ok_or_else(|| {
                PluginError::invalid_input(format!(
                    "provider-siliconflow 不支持路径 `{gateway_path}`"
                ))
            })?;
            let pool = pool_of(&args, site);
            let (key_id, key) = acquire_valid(&pool)?;
            let resp = match host::http_send(&json!({
                "method": "POST",
                "url": url,
                "headers": auth_headers(&req["headers"], &key),
                "body": req.get("body").cloned().unwrap_or(Value::Null),
                "timeout-ms": req.get("timeout-ms").and_then(Value::as_u64).unwrap_or(CALL_TIMEOUT_MS),
            })) {
                Ok(r) => r,
                Err(e) => {
                    report_send_failure(&pool, &key_id, &e);
                    return Err(e);
                }
            };
            let status = resp.get("status").and_then(Value::as_u64).unwrap_or(0) as u16;
            let (outcome, retry) = key_outcome(status, retry_after_ms(&resp["headers"]));
            host::keypool_report(&pool, &key_id, outcome, retry);
            Ok(resp)
        })())
    }

    pub fn quota(args: Value) -> Option<Value> {
        result((|| {
            let site = resolve_site(str_of(&args, "provider-id"))?;
            let pool = pool_of(&args, site);
            let (key_id, key) = acquire_valid(&pool)?;
            let (status, headers, body) = match http(
                "GET",
                &site.user_info_url(),
                bearer_json_headers(&key),
                None,
                METADATA_TIMEOUT_MS,
            ) {
                Ok(r) => r,
                Err(e) => {
                    report_send_failure(&pool, &key_id, &e);
                    return Err(e);
                }
            };
            match parse_user_info_quota(site, status, &body) {
                QuotaParseOutcome::Snapshot(snap) => {
                    host::keypool_report(&pool, &key_id, "ok", None);
                    Ok(snap)
                }
                QuotaParseOutcome::Retired(msg) => {
                    host::keypool_report(&pool, &key_id, "ok", None);
                    Err(PluginError::unsupported(msg))
                }
                QuotaParseOutcome::HttpError(err_status, detail) => {
                    let (outcome, retry) = key_outcome(err_status, retry_after_ms(&headers));
                    host::keypool_report(&pool, &key_id, outcome, retry);
                    let suffix = detail.map(|d| format!("：{d}")).unwrap_or_default();
                    Err(match outcome {
                        "unauthorized" => PluginError::new(
                            "unauthorized",
                            format!("{} 密钥无效（HTTP {err_status}）{suffix}", site.label()),
                        ),
                        "rate-limited" => PluginError::quota_exhausted(
                            format!("{} 余额查询限流{suffix}", site.label()),
                            retry,
                        ),
                        _ => PluginError::internal(format!(
                            "查询 {} 余额失败（HTTP {err_status}）{suffix}",
                            site.label()
                        )),
                    })
                }
            }
        })())
    }

    pub fn ui_describe(_: Value) -> Option<Value> {
        result(Ok(describe(&settings("default"))))
    }

    pub fn ui_invoke_action(args: Value) -> Option<Value> {
        let call = args.get("call").unwrap_or(&args);
        if str_of(call, "action") != "test_connection" {
            return api_key_only(args);
        }
        let target_id = call
            .get("provider_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let candidates: Vec<&str> = match target_id {
            Some(id) => vec![id],
            None => vec![CN_PROVIDER_ID, GLOBAL_PROVIDER_ID],
        };
        let mut last_err: Option<PluginError> = None;
        for id in candidates {
            let Some(reply) = models(json!({ "provider-id": id, "cred": {} })) else {
                continue;
            };
            match zenpie_plugin::unwrap_result(reply) {
                Ok(list) => {
                    let count = list.as_array().map_or(0, Vec::len);
                    return result(Ok(json!({
                        "ok": true,
                        "provider_id": id,
                        "models_count": count,
                        "message": format!("已连接到 {id}（获取到 {count} 个可用模型）。"),
                    })));
                }
                Err(e) => {
                    if target_id.is_some() || e.code != "invalid-input" {
                        return result(Err(e));
                    }
                    last_err = Some(e);
                }
            }
        }
        result(Err(last_err.unwrap_or_else(|| {
            PluginError::invalid_input("尚未配置 SiliconFlow 国内站或国际站 API 密钥")
        })))
    }
}

#[cfg(target_arch = "wasm32")]
use wasm::{call, models, quota, ui_describe, ui_invoke_action};

#[cfg(not(target_arch = "wasm32"))]
fn models(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn call(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn quota(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn ui_describe(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn ui_invoke_action(_: Value) -> Option<Value> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use zenpie_decl::{
        PluginUiDescribe, validate_actions, validate_config_schema, validate_status_view,
    };

    #[test]
    fn routing_models_and_ui_decl_validate() {
        assert_eq!(
            upstream_url(Site::Cn, "/v1/chat/completions").as_deref(),
            Some("https://api.siliconflow.cn/v1/chat/completions")
        );
        assert_eq!(
            upstream_url(Site::Cn, EMBEDDINGS_PATH).as_deref(),
            Some("https://api.siliconflow.cn/v1/embeddings")
        );
        assert_eq!(
            upstream_url(Site::Global, RERANK_PATH).as_deref(),
            Some("https://api.siliconflow.com/v1/rerank")
        );
        assert_eq!(upstream_url(Site::Cn, "/v1/responses"), None);
        assert!(resolve_site("unknown").is_err());

        let models = parse_models(
            &json!({
                "data": [
                    {"id": "deepseek-ai/DeepSeek-R1"},
                    {"id": "BAAI/bge-large-zh-v1.5", "type": "embedding"},
                    {"id": "BAAI/bge-reranker-v2-m3", "type": "reranker"}
                ]
            }),
            None,
        );
        assert_eq!(models.len(), 3);
        assert_eq!(models[0]["capabilities"]["reasoning"], true);
        assert_eq!(models[1]["protocols"], json!(["embeddings"]));
        assert_eq!(models[2]["protocols"], json!(["rerank"]));

        let ui: PluginUiDescribe = serde_json::from_value(describe(&json!({}))).expect("decl");
        validate_config_schema(ui.config_schema.as_ref().expect("schema")).expect("schema");
        validate_actions(&ui.actions).expect("actions");
        validate_status_view(ui.status.as_ref().expect("status")).expect("status");
    }

    #[test]
    fn quota_handles_live_balance_and_retired_endpoint() {
        let cn_live = br#"{"code":20000,"status":true,"data":{"balance":"1.50","chargeBalance":"10.00","totalBalance":"11.50"}}"#;
        match parse_user_info_quota(Site::Cn, 200, cn_live) {
            QuotaParseOutcome::Snapshot(snap) => {
                assert_eq!(snap["currency"], "CNY");
                assert_eq!(snap["balance"], 11.5);
                assert_eq!(snap["display"], "¥11.50");
                assert_eq!(snap["top_up"], 10.0);
                assert_eq!(snap["bonus"], 1.5);
            }
            other => panic!("unexpected: {other:?}"),
        }

        let global_live = br#"{"code":20000,"status":true,"data":{"totalBalance":25.75}}"#;
        match parse_user_info_quota(Site::Global, 200, global_live) {
            QuotaParseOutcome::Snapshot(snap) => {
                assert_eq!(snap["currency"], "USD");
                assert_eq!(snap["balance"], 25.75);
                assert_eq!(snap["display"], "$25.75");
            }
            other => panic!("unexpected: {other:?}"),
        }

        match parse_user_info_quota(Site::Cn, 410, b"") {
            QuotaParseOutcome::Retired(msg) => assert!(msg.contains("cloud.siliconflow.cn")),
            other => panic!("unexpected: {other:?}"),
        }

        let code_20092 = br#"{"code":20092,"message":"endpoint retired","status":false}"#;
        match parse_user_info_quota(Site::Global, 200, code_20092) {
            QuotaParseOutcome::Retired(msg) => assert!(msg.contains("cloud.siliconflow.com")),
            other => panic!("unexpected: {other:?}"),
        }
    }
}
