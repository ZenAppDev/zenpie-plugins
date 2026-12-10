//! `provider-zenmux`：ZenMux 模型供应商（`provider` 多例槽位）。
//!
//! 一个插件导出两个互不串账的 provider，各自使用同名 KeyPool：
//!
//! | provider id | 计费方式 | 推理 Key 前缀 |
//! | --- | --- | --- |
//! | `zenmux-builder` | Builder Plan（订阅额度，按 Flows 计） | `sk-subs-`、`sk-ss-v1-` |
//! | `zenmux-payg` | Pay As You Go（按 token 计费） | `sk-payg-`、`sk-ai-v1-` |
//!
//! 两套前缀互不重叠：放错池或格式不合法的 Key 在发出任何请求之前就被拒绝并标记失效，插件从不替用户切换计费方式。
//!
//! - `call`：网关同协议零拷贝直通（`POST`）：
//!   - `/v1/chat/completions` → `https://zenmux.ai/api/v1/chat/completions`
//!   - `/v1/responses` → `https://zenmux.ai/api/v1/responses`
//!   - `/v1/messages` → `https://zenmux.ai/api/anthropic/v1/messages`
//!   - `/v1beta/models/{publisher}/{name}:{generateContent|streamGenerateContent}`（含 `/v1/models/...`、
//!     `/v1/publishers/{publisher}/models/{name}:{action}`）→
//!     `https://zenmux.ai/api/vertex-ai/v1/publishers/{publisher}/models/{name}:{action}`（流式保留 `?alt=sse`）
//!
//!   请求体与响应体句柄原样直通（字节不进 Wasm 内存），流式 SSE 与工具调用不受影响；
//!   上游状态码按 ZenMux 错误码表回报 KeyPool，见 [`key_outcome`]。
//! - `models`：合并 `GET /api/v1/models`（带推理 Key）与 `GET /api/frontend/model/available/list`（无鉴权），
//!   只保留本插件可服务的文本/多模态对话模型，附带 `supported_apis`、`protocols`、`preferred_api`、
//!   `limit`、归一化 `capabilities` 与 PAYG `cost`；支持模块设置里的可选按计划模型白名单。
//! - `quota`：用管理 Key（`sk-mg-v1-` 或 `sk-mgmt-`，放在独立 KeyPool `zenmux-management`）查 Builder 订阅额度或 PAYG 余额；
//!   不配管理 Key 不影响推理。

pub mod catalog;
pub mod pricing;
pub mod quota;
pub mod routing;

use serde_json::{Value, json};
use zenpie_plugin::{PluginError, result};

pub use catalog::{
    api_to_protocol, catalog_models, chat_models, family_preferred_api, is_model_id,
    parse_allowlist, protocols_for_apis, select_preferred_api,
};
pub use pricing::{FlatPrices, model_cost};
pub use quota::quota_view;
pub use routing::{
    auth_headers, error_type, is_allowed_inference_method, key_outcome, management_key_outcome,
    upstream_url,
};

/// OpenAI 兼容接口的根地址（模型列表与管理接口也在它下面）。
pub const API_BASE: &str = "https://zenmux.ai/api/v1";
/// Anthropic 兼容接口的根地址。
pub const ANTHROPIC_BASE: &str = "https://zenmux.ai/api/anthropic/v1";
/// Google Gemini / Vertex AI 兼容接口的根地址。
pub const GEMINI_BASE: &str = "https://zenmux.ai/api/vertex-ai/v1";

/// 网关的 OpenAI Chat Completions 入口。
pub const CHAT_PATH: &str = "/v1/chat/completions";
/// 网关的 OpenAI Responses 入口。
pub const RESPONSES_PATH: &str = "/v1/responses";
/// 网关的 Anthropic Messages 入口。
pub const MESSAGES_PATH: &str = "/v1/messages";
/// 网关的向量嵌入透传入口。
pub const EMBEDDINGS_PATH: &str = zenpie_plugins_kit::EMBEDDINGS_PATH;
/// 网关的文档重排透传入口。
pub const RERANK_PATH: &str = zenpie_plugins_kit::RERANK_PATH;
/// 网关的 TypeSafe Jev `systemone` 结构化判定透传入口。
pub const SYSTEMONE_PATH: &str = zenpie_plugins_kit::SYSTEMONE_PATH;
/// `/v1/chat/completions` 对应的 ZenMux 上游。
pub const CHAT_URL: &str = "https://zenmux.ai/api/v1/chat/completions";
/// `/v1/responses` 对应的 ZenMux 上游。
pub const RESPONSES_URL: &str = "https://zenmux.ai/api/v1/responses";
/// `/v1/messages` 对应的 ZenMux 上游。
pub const MESSAGES_URL: &str = "https://zenmux.ai/api/anthropic/v1/messages";
/// `/v1/embeddings` 对应的 ZenMux 上游。
pub const EMBEDDINGS_URL: &str = "https://zenmux.ai/api/v1/embeddings";
/// `/v1/rerank` 对应的 ZenMux 上游。
pub const RERANK_URL: &str = "https://zenmux.ai/api/v1/rerank";
/// `/v1/systemone` 对应的 ZenMux 上游。
pub const SYSTEMONE_URL: &str = "https://zenmux.ai/api/v1/systemone";
/// 推理模型列表接口。
pub const MODELS_URL: &str = "https://zenmux.ai/api/v1/models";
/// 前端模型详情接口（公开只读，不发 API Key；提供各端点 `suitable_api` 与单价元数据）。
pub const MODEL_DETAILS_URL: &str = "https://zenmux.ai/api/frontend/model/available/list";
/// 本插件支持的 ZenPie 协议集合。
pub const PROTOCOLS: [&str; 4] = ["openai", "openai_responses", "anthropic", "gemini"];

/// 一套计费方式（一个 provider id）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Plan {
    /// provider id，也是缺省 KeyPool 名。
    pub id: &'static str,
    /// 展示名。
    pub label: &'static str,
    /// 该计费方式签发的推理 Key 前缀，任一匹配即可。
    pub key_prefixes: &'static [&'static str],
    /// 额度端点（相对 [`API_BASE`]）。
    pub usage_path: &'static str,
}

/// Builder Plan：订阅额度，按 Flows 计。
pub const BUILDER: Plan = Plan {
    id: "zenmux-builder",
    label: "ZenMux Builder Plan",
    key_prefixes: &["sk-subs-", "sk-ss-v1-"],
    usage_path: "management/subscription/detail",
};

/// Pay As You Go：按 token 计费。
pub const PAYG: Plan = Plan {
    id: "zenmux-payg",
    label: "ZenMux Pay As You Go",
    key_prefixes: &["sk-payg-", "sk-ai-v1-"],
    usage_path: "management/payg/balance",
};

/// 本插件导出的全部 provider。
pub const PLANS: [Plan; 2] = [BUILDER, PAYG];

/// 存放管理 Key 的 KeyPool，两套计费方式共用，只用于 `quota`。
pub const MANAGEMENT_POOL: &str = "zenmux-management";
/// ZenMux 官方文档主推的管理 Key 前缀（个人账户创建于控制台 Management API Key 页面）。
pub const MANAGEMENT_KEY_PREFIX: &str = "sk-mg-v1-";
/// 支持的管理 Key 前缀集合（同时兼容官方文档 `sk-mg-v1-` 与 `sk-mgmt-`）。
pub const MANAGEMENT_KEY_PREFIXES: &[&str] = &["sk-mg-v1-", "sk-mgmt-"];
/// ZenMux Builder Plan 控制台地址。
pub const SUBSCRIPTION_CONSOLE_URL: &str = "https://zenmux.ai/platform/subscription";
/// ZenMux Pay As You Go 控制台地址。
pub const PAYG_CONSOLE_URL: &str = "https://zenmux.ai/platform/pay-as-you-go";
/// ZenMux Management API Key 控制台地址。
pub const MANAGEMENT_CONSOLE_URL: &str = "https://zenmux.ai/platform/management";

/// 不转发给上游的请求头：客户端自带的凭据，以及宿主保留头（复用 `zenpie-plugins-kit`）。
pub use zenpie_plugins_kit::STRIPPED_HEADERS;

/// 客户端没带 `anthropic-version` 时使用的版本。
pub const ANTHROPIC_VERSION: &str = "2023-06-01";

/// 需要读响应体才能判定 Key 是否失效的状态码（`403` 有两种含义，见 [`key_outcome`]）。
pub const BODY_INSPECTED_STATUS: u16 = 403;
/// 读上游错误体的上限；只为了看 `error.type`，超出部分丢弃。
pub const ERROR_BODY_CAP: usize = 64 * 1024;

/// `429` 没带 `Retry-After` 时的冷却时长。
///
/// Builder Plan 的限速只有 10–15 RPM，超出是常态且很快恢复；若套用宿主缺省的指数退避
/// （15 s → 300 s），一次突发就会把 Key 锁住几分钟。
pub const RATE_LIMIT_RETRY_MS: u64 = 5_000;

/// 按 provider id 查计费方式。
pub fn plan(id: &str) -> Option<&'static Plan> {
    PLANS.iter().find(|p| p.id == id)
}

/// Key 以 `prefixes` 之一开头，且后缀非空并仅含 `[A-Za-z0-9_-]`（与 `magpie-zenmux` 一致）。
fn has_valid_key_format(key: &str, prefixes: &[&str]) -> bool {
    prefixes.iter().any(|prefix| {
        key.strip_prefix(prefix).is_some_and(|rest| {
            !rest.is_empty()
                && rest
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        })
    })
}

/// 校验推理 Key 属于该计费方式且字符合法，返回去掉首尾空白后的 Key。
pub fn check_key(plan: &Plan, secret: &str) -> Result<String, PluginError> {
    let key = secret.trim();
    if has_valid_key_format(key, plan.key_prefixes) {
        Ok(key.to_string())
    } else {
        Err(PluginError::new(
            "unauthorized",
            format!(
                "{} 需要 {} 开头的 API Key",
                plan.label,
                plan.key_prefixes.join(" 或 ")
            ),
        ))
    }
}

/// 校验管理 Key（支持 `sk-mg-v1-` 与 `sk-mgmt-` 前缀），返回去掉首尾空白后的 Key。
pub fn check_management_key(secret: &str) -> Result<String, PluginError> {
    let key = secret.trim();
    if has_valid_key_format(key, MANAGEMENT_KEY_PREFIXES) {
        Ok(key.to_string())
    } else {
        Err(PluginError::new(
            "unauthorized",
            format!(
                "ZenMux 管理 Key 需要以 {} 开头",
                MANAGEMENT_KEY_PREFIXES.join(" 或 ")
            ),
        ))
    }
}

/// 解析 `provider.quota` 应当读取的管理 KeyPool 名称。
///
/// 缺省为 [`MANAGEMENT_POOL`]（`zenmux-management`）。若宿主经 `cred.pool` 显式传入了自定义管理池名则遵循它；
/// 若传入的是推理计划池（`zenmux-builder` / `zenmux-payg`，例如旧版宿主未识别 `quota_pool`），则安全回退到
/// [`MANAGEMENT_POOL`]，绝不误取推理 Key 并将其标为失效。
pub fn quota_pool_of(args: &Value) -> String {
    let pool = zenpie_plugins_kit::str_of(&args["cred"], "pool").trim();
    if pool.is_empty() || PLANS.iter().any(|p| p.id == pool) {
        MANAGEMENT_POOL.to_string()
    } else {
        pool.to_string()
    }
}

/// 独立附加 KeyPool 通用声明：让 Core / 桌面端无需硬编码 `"zenmux"` 即可渲染第二把加密密钥入口。
pub fn extra_pools_payload() -> Value {
    json!([
        {
            "pool": MANAGEMENT_POOL,
            "label": "Management Key（用量/配额查询）",
            "description": format!(
                "ZenMux 独立管理密钥（{} 开头），仅用于查询订阅额度与 PAYG 余额，不参与推理调用",
                MANAGEMENT_KEY_PREFIXES.join(" 或 ")
            ),
            "purpose": "quota",
            "optional": true,
            "prefixes": MANAGEMENT_KEY_PREFIXES,
            "console_url": MANAGEMENT_CONSOLE_URL,
        }
    ])
}

/// `provider.list-providers` 返回值（纯函数）：同时暴露 `quota_supported`、`quota_pool` 与通用 `extra_pools`。
pub fn providers_payload() -> Value {
    let extra_pools = extra_pools_payload();
    Value::Array(
        PLANS
            .iter()
            .map(|p| {
                json!({
                    "id": p.id,
                    "name": p.label,
                    "kind": "zenmux",
                    "protocols": PROTOCOLS,
                    "auth": ["api_key"],
                    "quota_supported": true,
                    "quota_pool": MANAGEMENT_POOL,
                    "extra_pools": extra_pools,
                })
            })
            .collect(),
    )
}

/// 设置页声明（`form_settings` 1.0 视图 + `zenpie-decl 1.1` 增量 `config_schema`）：
/// 凭据一律在宿主的 KeyPool 加密管理，不落明文到插件设置。
pub fn describe() -> Value {
    let key_pool = |id: &str| format!("provider-zenmux/{id}");
    let mgmt_prefixes = MANAGEMENT_KEY_PREFIXES.join(" / ");
    json!({
        "layout": "form_settings",
        "nodes": [
            {"type": "section", "title": "计费方式与 KeyPool", "children": [
                {"type": "table",
                 "columns": ["Provider", "计费方式", "推理 Key 前缀", "KeyPool"],
                 "rows": [
                    [BUILDER.id, "Builder Plan（订阅额度，按 Flows 计）", BUILDER.key_prefixes.join(" / "), key_pool(BUILDER.id)],
                    [PAYG.id, "Pay As You Go（按 token 计费）", PAYG.key_prefixes.join(" / "), key_pool(PAYG.id)]
                 ]}
            ]},
            {"type": "section", "title": "网关入口与上游", "children": [
                {"type": "table", "columns": ["网关路径", "协议", "ZenMux 上游"], "rows": [
                    [CHAT_PATH, "openai", CHAT_URL],
                    [RESPONSES_PATH, "openai_responses", RESPONSES_URL],
                    [MESSAGES_PATH, "anthropic", MESSAGES_URL],
                    [EMBEDDINGS_PATH, "embeddings", EMBEDDINGS_URL],
                    [RERANK_PATH, "rerank", RERANK_URL],
                    [SYSTEMONE_PATH, "systemone", SYSTEMONE_URL],
                    ["/v1beta/models/{vendor}/{model}:{action}", "gemini", format!("{GEMINI_BASE}/publishers/{{vendor}}/models/{{model}}:{{action}}")]
                ]}
            ]},
            {"type": "section", "title": "额度查询（可选）", "children": [
                {"type": "key_value", "label": "管理 Key（Management API Key）",
                 "value": format!("{mgmt_prefixes} 开头，加进 KeyPool {}；仅用于查询订阅额度与 PAYG 余额，不参与推理调用", key_pool(MANAGEMENT_POOL))},
                {"type": "link", "label": "ZenMux Management API Key 控制台", "url": MANAGEMENT_CONSOLE_URL},
                {"type": "link", "label": "ZenMux Builder Plan 控制台", "url": SUBSCRIPTION_CONSOLE_URL},
                {"type": "link", "label": "ZenMux Pay As You Go 控制台", "url": PAYG_CONSOLE_URL}
            ]}
        ],
        "config_schema": {
            "title": "ZenMux 凭据与额度配置",
            "description": "推理 Key 按计费方式隔离，Management Key 仅用于查询订阅额度与 PAYG 余额，不参与推理调用。",
            "module": "default",
            "fields": [
                {
                    "key": "builder_api_key",
                    "label": "Builder Plan API Key",
                    "description": format!("订阅制推理密钥（{} 开头），按 Flows 计费。", BUILDER.key_prefixes.join(" 或 ")),
                    "group": "推理凭据（按计费隔离）",
                    "kind": { "type": "secret", "pool": BUILDER.id },
                    "required": false,
                    "placeholder": "sk-ss-v1-..."
                },
                {
                    "key": "payg_api_key",
                    "label": "Pay As You Go API Key",
                    "description": format!("按量付费推理密钥（{} 开头），按 token 计费。", PAYG.key_prefixes.join(" 或 ")),
                    "group": "推理凭据（按计费隔离）",
                    "kind": { "type": "secret", "pool": PAYG.id },
                    "required": false,
                    "placeholder": "sk-ai-v1-..."
                },
                {
                    "key": "management_key",
                    "label": "Management Key（用量/配额查询）",
                    "description": format!(
                        "ZenMux 独立管理密钥（{} 开头），仅用于查询 Builder 订阅额度与 PAYG 余额，不参与推理调用；不配置不影响推理。",
                        MANAGEMENT_KEY_PREFIXES.join(" 或 ")
                    ),
                    "group": "用量与配额（可选）",
                    "kind": { "type": "secret", "pool": MANAGEMENT_POOL },
                    "required": false,
                    "placeholder": "sk-mg-v1-..."
                }
            ]
        },
        "actions": [
            {
                "id": "test_connection",
                "label": "Test Connection",
                "description": "Verify ZenMux API credentials by querying `/api/v1/models`.",
                "style": "default"
            }
        ],
        "status": {
            "summary": "ZenMux Builder & PAYG ready · 4 chat + 3 passthrough protocols",
            "tone": "ok",
            "items": [
                {
                    "label": "Plans / KeyPools",
                    "value": format!("{}, {}", BUILDER.id, PAYG.id),
                    "tone": "ok",
                    "mono": true
                },
                {
                    "label": "Quota Pool (Optional)",
                    "value": MANAGEMENT_POOL,
                    "tone": "neutral",
                    "mono": true
                },
                {
                    "label": "Protocols",
                    "value": "openai · responses · anthropic · gemini · embeddings · rerank · systemone",
                    "tone": "neutral",
                    "mono": true
                }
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
        "provider-zenmux 使用 API Key，经 KeyPool 管理凭据",
    )))
}

#[cfg(target_arch = "wasm32")]
mod wasm {
    use super::*;
    use zenpie_plugin::guest::host;
    use zenpie_plugins_kit::{
        header, retry_after_ms, str_of,
        wasm::{
            acquire_key as acquire, bearer_json_headers as bearer, http, report_send_failure,
            settings,
        },
    };

    /// 元数据请求（模型列表、详情、额度）的超时。
    const METADATA_TIMEOUT_MS: u32 = 15_000;
    /// 推理请求超时，与网关给单次请求的预算一致。
    const CALL_TIMEOUT_MS: u64 = 600_000;
    /// 读错误体的块大小。
    const CHUNK: usize = 8 * 1024;

    /// 请求要用哪个 KeyPool：网关在 `cred.pool` 里指定了就用它，否则用 provider 同名的池。
    fn pool_of(args: &Value) -> String {
        let pool = str_of(&args["cred"], "pool");
        if pool.is_empty() {
            str_of(args, "provider-id").to_string()
        } else {
            pool.to_string()
        }
    }

    /// 请求对应的计费方式；不认识的 provider id 是入参错误。
    fn plan_of(args: &Value) -> Result<&'static Plan, PluginError> {
        let id = str_of(args, "provider-id");
        plan(id).ok_or_else(|| {
            PluginError::invalid_input(format!(
                "provider-zenmux 没有 `{id}` 这个 provider（可用：{}）",
                PLANS.iter().map(|p| p.id).collect::<Vec<_>>().join("、")
            ))
        })
    }

    /// 领一把该计费方式的推理 Key；前缀或格式不符就标记失效，不发任何请求。
    fn acquire_plan_key(plan: &Plan, pool: &str) -> Result<(String, String), PluginError> {
        let (key_id, secret) = acquire(pool)?;
        match check_key(plan, &secret) {
            Ok(key) => Ok((key_id, key)),
            Err(e) => {
                host::keypool_report(pool, &key_id, "unauthorized", None);
                Err(e)
            }
        }
    }

    /// 拉取公开模型详情接口（不发送 API Key）；失败或响应异常时返回 `None`，不影响基础模型目录。
    fn fetch_model_details() -> Option<Value> {
        let (status, _, body) = http(
            "GET",
            MODEL_DETAILS_URL,
            vec![header("accept", "application/json")],
            None,
            METADATA_TIMEOUT_MS,
        )
        .ok()?;
        if !(200..300).contains(&status) {
            return None;
        }
        let v: Value = serde_json::from_slice(&body).ok()?;
        if v.get("success") == Some(&Value::Bool(false))
            || !v.get("data").is_some_and(Value::is_array)
        {
            return None;
        }
        Some(v)
    }

    pub fn list_providers(_: Value) -> Option<Value> {
        result(Ok(providers_payload()))
    }

    pub fn models(args: Value) -> Option<Value> {
        result((|| {
            let plan = plan_of(&args)?;
            let allowlist = parse_allowlist(&settings("default"), plan)?;
            if allowlist.as_deref().is_some_and(<[String]>::is_empty) {
                return Ok(Value::Array(Vec::new()));
            }
            let pool = pool_of(&args);
            let (key_id, key) = acquire_plan_key(plan, &pool)?;
            let (status, headers, body) =
                match http("GET", MODELS_URL, bearer(&key), None, METADATA_TIMEOUT_MS) {
                    Ok(resp) => resp,
                    Err(e) => {
                        report_send_failure(&pool, &key_id, &e);
                        return Err(e);
                    }
                };
            let err_ty = error_type(&body);
            // GET /api/v1/models 不涉及内容安全拦截；403 若非 safety_check_failed 均视为凭据无权
            let (outcome, retry) =
                if status == 403 && err_ty.as_deref() != Some("safety_check_failed") {
                    ("unauthorized", None)
                } else {
                    key_outcome(status, err_ty.as_deref(), retry_after_ms(&headers))
                };
            host::keypool_report(&pool, &key_id, outcome, retry);
            if status >= 400 {
                let message = format!("获取 ZenMux 模型列表失败：上游返回 {status}");
                return Err(match outcome {
                    "unauthorized" => PluginError::new("unauthorized", message),
                    "rate-limited" => PluginError::quota_exhausted(message, retry),
                    _ => PluginError::internal(message),
                });
            }
            let v: Value = serde_json::from_slice(&body)
                .map_err(|_| PluginError::internal("ZenMux 模型列表不是合法 JSON"))?;
            if !v.get("data").is_some_and(Value::is_array) {
                return Err(PluginError::internal("ZenMux 模型列表缺少 data 数组"));
            }
            let details = fetch_model_details();
            Ok(Value::Array(catalog_models(
                &v,
                details.as_ref(),
                plan,
                allowlist.as_deref(),
            )))
        })())
    }

    /// 读完 `403` 的响应体（最多 [`ERROR_BODY_CAP`] 字节）再装回响应，取出 `error.type`。
    /// ZenMux 的错误体是短 JSON，不必走流式改写路径。
    fn inspect_body(mut resp: Value) -> Result<(Value, Option<String>), PluginError> {
        let Some(handle) = resp.get("body").and_then(Value::as_u64) else {
            return Ok((resp, None));
        };
        let handle = handle as u32;
        let mut bytes = Vec::new();
        let mut buf = [0u8; CHUNK];
        while let Some(n) = host::body_read_chunk(handle, &mut buf)? {
            let keep = n.min(ERROR_BODY_CAP.saturating_sub(bytes.len()));
            bytes.extend_from_slice(&buf[..keep]);
        }
        host::body_drop(handle);
        let rebuilt = host::body_from_bytes(&bytes);
        if let Some(obj) = resp.as_object_mut() {
            obj.insert("body".into(), json!(rebuilt));
        }
        Ok((resp, error_type(&bytes)))
    }

    pub fn call(args: Value) -> Option<Value> {
        result((|| {
            let plan = plan_of(&args)?;
            let req = &args["req"];
            let method = req.get("method").and_then(Value::as_str).unwrap_or("POST");
            if !is_allowed_inference_method(method) {
                return Err(PluginError::invalid_input(format!(
                    "provider-zenmux 推理接口只支持 POST，收到 `{method}`"
                )));
            }
            let gateway_path = str_of(req, "url");
            let url = upstream_url(gateway_path).ok_or_else(|| {
                PluginError::invalid_input(format!(
                    "provider-zenmux 不支持推理路径 `{gateway_path}`（支持 {CHAT_PATH}、{RESPONSES_PATH}、{MESSAGES_PATH}、{EMBEDDINGS_PATH}、{RERANK_PATH}、{SYSTEMONE_PATH} 与 /v1beta/models/{{vendor}}/{{model}}:{{generateContent|streamGenerateContent}}）"
                ))
            })?;
            let pool = pool_of(&args);
            let (key_id, key) = acquire_plan_key(plan, &pool)?;
            let resp = match host::http_send(&json!({
                "method": "POST",
                "url": url,
                "headers": auth_headers(&req["headers"], &key, gateway_path),
                // 句柄直通：客户端请求体不进 Wasm 内存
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
            let (resp, error_type) = if status == BODY_INSPECTED_STATUS {
                inspect_body(resp)?
            } else {
                (resp, None)
            };
            let (outcome, retry) = key_outcome(
                status,
                error_type.as_deref(),
                retry_after_ms(&resp["headers"]),
            );
            host::keypool_report(&pool, &key_id, outcome, retry);
            // 响应句柄原样交回网关（流式 SSE 直通）；状态码由网关决定是否跨源回退
            Ok(resp)
        })())
    }

    /// 从管理接口错误体提取人类可读的错误摘要（支持 `{message}` 与 `{error: {message}}`）。
    fn management_error_detail(body: &[u8]) -> Option<String> {
        let v: Value = serde_json::from_slice(body).ok()?;
        let msg = v
            .get("message")
            .and_then(Value::as_str)
            .or_else(|| v.pointer("/error/message").and_then(Value::as_str))?
            .trim();
        (!msg.is_empty()).then(|| msg.to_string())
    }

    pub fn quota(args: Value) -> Option<Value> {
        result((|| {
            let plan = plan_of(&args)?;
            let pool = quota_pool_of(&args);
            let prefixes = MANAGEMENT_KEY_PREFIXES.join(" 或 ");
            let (key_id, secret) = acquire(&pool).map_err(|e| match e.code.as_str() {
                "invalid-input" => PluginError::invalid_input(format!(
                    "查看额度需要 ZenMux 管理 Key（{prefixes} 开头）：请把它加进 KeyPool `{pool}`（可在 {MANAGEMENT_CONSOLE_URL} 创建）；它不参与推理，可以不配"
                )),
                "needs-reauth" => PluginError::new(
                    "needs-reauth",
                    format!(
                        "KeyPool `{pool}` 当前没有可用的 ZenMux 管理 Key（{prefixes} 开头）：请前往 {MANAGEMENT_CONSOLE_URL} 创建或更新管理 Key；它不参与推理，不影响模型调用"
                    ),
                ),
                _ => e,
            })?;
            let key = match check_management_key(&secret) {
                Ok(key) => key,
                Err(e) => {
                    host::keypool_report(&pool, &key_id, "unauthorized", None);
                    return Err(e);
                }
            };
            let (status, headers, body) = match http(
                "GET",
                &format!("{API_BASE}/{}", plan.usage_path),
                bearer(&key),
                None,
                METADATA_TIMEOUT_MS,
            ) {
                Ok(resp) => resp,
                Err(e) => {
                    report_send_failure(&pool, &key_id, &e);
                    return Err(e);
                }
            };
            let (outcome, retry) = management_key_outcome(status, retry_after_ms(&headers));
            host::keypool_report(&pool, &key_id, outcome, retry);
            if status >= 400 {
                let detail = management_error_detail(&body);
                return Err(match outcome {
                    "unauthorized" => {
                        PluginError::new("unauthorized", "ZenMux 管理 Key 无效或已被吊销")
                    }
                    "rate-limited" => {
                        PluginError::quota_exhausted("ZenMux 管理接口限流，请稍后再试", retry)
                    }
                    _ => PluginError::internal(match detail {
                        Some(msg) => format!("查询 ZenMux 额度失败：上游返回 {status}（{msg}）"),
                        None => format!("查询 ZenMux 额度失败：上游返回 {status}"),
                    }),
                });
            }
            let v: Value = serde_json::from_slice(&body)
                .map_err(|_| PluginError::internal("ZenMux 额度响应不是合法 JSON"))?;
            if v.get("success") == Some(&Value::Bool(false)) {
                let message = str_of(&v, "message").trim();
                return Err(PluginError::internal(if message.is_empty() {
                    "查询 ZenMux 额度失败".to_string()
                } else {
                    format!("查询 ZenMux 额度失败：{message}")
                }));
            }
            quota_view(plan, v.get("data").unwrap_or(&Value::Null))
        })())
    }

    pub fn ui_describe(_: Value) -> Option<Value> {
        result(Ok(describe()))
    }

    pub fn ui_invoke_action(args: Value) -> Option<Value> {
        let call = args.get("call").unwrap_or(&args);
        if str_of(call, "action") != "test_connection" {
            return api_key_only(args);
        }
        let target_id = call
            .get("provider_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(PAYG.id);
        let Some(reply) = models(json!({ "provider-id": target_id, "cred": {} })) else {
            return result(Err(PluginError::internal("测试连接未返回结果")));
        };
        match zenpie_plugin::unwrap_result(reply) {
            Ok(list) => {
                let count = list.as_array().map_or(0, Vec::len);
                result(Ok(json!({
                    "ok": true,
                    "provider_id": target_id,
                    "models_count": count,
                    "message": format!("Connected to {target_id} ({count} models available)."),
                })))
            }
            Err(e) => result(Err(e)),
        }
    }
}

#[cfg(target_arch = "wasm32")]
use wasm::{call, list_providers, models, quota, ui_describe, ui_invoke_action};

#[cfg(not(target_arch = "wasm32"))]
fn ui_invoke_action(_: Value) -> Option<Value> {
    None
}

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
fn quota(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn ui_describe(_: Value) -> Option<Value> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use zenpie_decl::{DeclNode, MAX_NODES, PageLayout, validate_layout, validate_tree};
    use zenpie_plugins_kit::{header, header_value};

    #[test]
    fn plans_are_found_by_id_and_never_share_key_prefixes() {
        assert_eq!(plan("zenmux-builder"), Some(&BUILDER));
        assert_eq!(plan("zenmux-payg"), Some(&PAYG));
        assert_eq!(plan("openai"), None);
        // 任一把 Key 只可能属于一套计费方式，管理 Key 也不会被当成推理 Key
        let all = || {
            PLANS
                .iter()
                .flat_map(|p| p.key_prefixes.iter())
                .chain(MANAGEMENT_KEY_PREFIXES.iter())
        };
        for a in all() {
            for b in all() {
                if a != b {
                    assert!(!a.starts_with(b), "`{a}` 与 `{b}` 前缀重叠");
                }
            }
        }
    }

    #[test]
    fn keys_are_checked_against_plan_prefixes_and_charset() {
        assert_eq!(
            check_key(&PAYG, "  sk-ai-v1-abc_DEF-123 \n").as_deref(),
            Ok("sk-ai-v1-abc_DEF-123")
        );
        assert!(check_key(&PAYG, "sk-payg-abc").is_ok());
        assert!(check_key(&BUILDER, "sk-subs-abc").is_ok());
        assert!(check_key(&BUILDER, "sk-ss-v1-abc").is_ok());

        // Builder 的 Key 放进了 PAYG 池
        let err = check_key(&PAYG, "sk-subs-abc").expect_err("放错池");
        assert_eq!(err.code, "unauthorized");
        assert!(err.message.contains("sk-payg-"), "{}", err.message);

        // 前缀不对、空后缀、占位符、含空白/非法字符：一律拒绝
        for malformed in [
            "",
            "sk-payg-",
            "sk-payg-...",
            "sk-payg-abc def",
            "sk-payg-abc\r\nx: 1",
            "sk-subs-abc",
            "sk-mg-v1-abc",
            "sk-mgmt-abc",
        ] {
            assert!(check_key(&PAYG, malformed).is_err(), "{malformed:?}");
        }
        assert_eq!(
            check_management_key(" sk-mg-v1-xyz_123-A ").as_deref(),
            Ok("sk-mg-v1-xyz_123-A")
        );
        assert_eq!(
            check_management_key(" sk-mgmt-xyz_123-A ").as_deref(),
            Ok("sk-mgmt-xyz_123-A")
        );
        for malformed in [
            "",
            "sk-payg-xyz",
            "sk-ai-v1-xyz",
            "sk-subs-xyz",
            "sk-ss-v1-xyz",
            "sk-mg-v1-",
            "sk-mgmt-",
            "sk-mg-v1-bad key",
            "sk-mgmt-bad key",
        ] {
            let err = check_management_key(malformed).expect_err(malformed);
            assert_eq!(err.code, "unauthorized", "{malformed:?}");
            assert!(
                err.message.contains("sk-mg-v1-") && err.message.contains("sk-mgmt-"),
                "{}",
                err.message
            );
        }
    }

    #[test]
    fn providers_payload_exposes_quota_pool_and_generic_extra_pools() {
        let payload = providers_payload();
        let list = payload.as_array().expect("providers array");
        assert_eq!(list.len(), 2);
        for (item, plan) in list.iter().zip(PLANS.iter()) {
            assert_eq!(item["id"], plan.id);
            assert_eq!(item["name"], plan.label);
            assert_eq!(item["kind"], "zenmux");
            assert_eq!(
                item["protocols"],
                json!(["openai", "openai_responses", "anthropic", "gemini"])
            );
            assert_eq!(item["auth"], json!(["api_key"]));
            assert_eq!(item["quota_supported"], true);
            assert_eq!(item["quota_pool"], MANAGEMENT_POOL);

            let extra = item["extra_pools"].as_array().expect("extra_pools array");
            assert_eq!(extra.len(), 1);
            assert_eq!(extra[0]["pool"], MANAGEMENT_POOL);
            assert_eq!(extra[0]["purpose"], "quota");
            assert_eq!(extra[0]["optional"], true);
            assert!(
                extra[0]["label"]
                    .as_str()
                    .is_some_and(|s| !s.trim().is_empty())
            );
            assert!(
                extra[0]["description"]
                    .as_str()
                    .is_some_and(|s| s.contains("sk-mg-v1-") && s.contains("sk-mgmt-"))
            );
            assert_eq!(extra[0]["prefixes"], json!(["sk-mg-v1-", "sk-mgmt-"]));
            assert_eq!(extra[0]["console_url"], MANAGEMENT_CONSOLE_URL);
        }
    }

    #[test]
    fn quota_pool_of_isolates_management_pool_from_inference_pools() {
        assert_eq!(
            quota_pool_of(&json!({"provider-id": "zenmux-builder"})),
            MANAGEMENT_POOL
        );
        assert_eq!(
            quota_pool_of(&json!({
                "provider-id": "zenmux-builder",
                "cred": {"pool": "zenmux-management"}
            })),
            MANAGEMENT_POOL
        );
        // 旧版宿主未识别 quota_pool 时传入推理池名：强制回退管理池，不碰推理 Key
        assert_eq!(
            quota_pool_of(&json!({
                "provider-id": "zenmux-builder",
                "cred": {"pool": "zenmux-builder"}
            })),
            MANAGEMENT_POOL
        );
        assert_eq!(
            quota_pool_of(&json!({
                "provider-id": "zenmux-payg",
                "cred": {"pool": "zenmux-payg"}
            })),
            MANAGEMENT_POOL
        );
        // 显式指定自定义管理池（非推理池）时原样使用
        assert_eq!(
            quota_pool_of(&json!({
                "provider-id": "zenmux-payg",
                "cred": {"pool": "team-zenmux-mgr"}
            })),
            "team-zenmux-mgr"
        );
    }

    #[test]
    fn gateway_paths_map_to_zenmux_endpoints() {
        assert_eq!(
            upstream_url(CHAT_PATH).as_deref(),
            Some("https://zenmux.ai/api/v1/chat/completions")
        );
        assert_eq!(
            upstream_url(RESPONSES_PATH).as_deref(),
            Some("https://zenmux.ai/api/v1/responses")
        );
        assert_eq!(
            upstream_url(MESSAGES_PATH).as_deref(),
            Some("https://zenmux.ai/api/anthropic/v1/messages")
        );
        assert_eq!(
            upstream_url("/v1beta/models/google/gemini-2.5-pro:generateContent").as_deref(),
            Some(
                "https://zenmux.ai/api/vertex-ai/v1/publishers/google/models/gemini-2.5-pro:generateContent"
            )
        );
        assert_eq!(
            upstream_url("/v1beta/models/google/gemini-2.5-pro:streamGenerateContent?alt=sse")
                .as_deref(),
            Some(
                "https://zenmux.ai/api/vertex-ai/v1/publishers/google/models/gemini-2.5-pro:streamGenerateContent?alt=sse"
            )
        );
        assert_eq!(
            upstream_url("/v1beta/models/google/gemini-2.5-pro:streamGenerateContent").as_deref(),
            Some(
                "https://zenmux.ai/api/vertex-ai/v1/publishers/google/models/gemini-2.5-pro:streamGenerateContent"
            ),
            "未带 alt=sse 时不强行改成 SSE"
        );
        // 兼容 %2F 编码斜杠、/v1/models 别名、/v1/publishers 写法，并剥离 key= 等多余参数
        assert_eq!(
            upstream_url(
                "/v1beta/models/google%2Fgemini-3.1-pro-preview:streamGenerateContent?key=zpk_secret&alt=sse"
            )
            .as_deref(),
            Some(
                "https://zenmux.ai/api/vertex-ai/v1/publishers/google/models/gemini-3.1-pro-preview:streamGenerateContent?alt=sse"
            )
        );
        assert_eq!(
            upstream_url("/v1/models/google/gemini-4-neon:generateContent?key=zpk_secret&alt=sse")
                .as_deref(),
            Some(
                "https://zenmux.ai/api/vertex-ai/v1/publishers/google/models/gemini-4-neon:generateContent"
            ),
            "非流式 generateContent 不透传 alt=sse 或 key"
        );
        assert_eq!(
            upstream_url("/v1/publishers/google/models/gemini-4-neon:generateContent").as_deref(),
            Some(
                "https://zenmux.ai/api/vertex-ai/v1/publishers/google/models/gemini-4-neon:generateContent"
            )
        );

        for rejected in [
            "/v1/models",
            "",
            "/v1/chat/completions/",
            "/v1/chat/completions?foo=1",
            "/v1/responses?foo=1",
            "/v1/messages?beta=true",
            "/v1beta/models/gemini-2.5-pro:generateContent",
            "/v1beta/models/google/gemini-2.5-pro:countTokens",
            "/v1beta/models/google/gemini-2.5-pro:predict",
            "/v1beta/models/../etc/passwd:generateContent",
            "/v1beta/models/google/a/b:generateContent",
            "/v1beta/models/google/gemini-2.5-pro:generateContent#frag",
            "https://evil.example/v1/messages",
        ] {
            assert_eq!(upstream_url(rejected), None, "{rejected}");
        }

        assert!(is_allowed_inference_method("POST"));
        assert!(is_allowed_inference_method("post"));
        assert!(!is_allowed_inference_method("GET"));
        assert!(!is_allowed_inference_method("DELETE"));
    }

    #[test]
    fn auth_headers_replace_client_credentials_and_preserve_native_agent_headers() {
        let client = json!([
            header("Authorization", "Bearer zpk_gateway_key"),
            header("x-api-key", "zpk_gateway_key"),
            header("x-goog-api-key", "zpk_gateway_key"),
            header("User-Agent", "claude-cli/1.0.42 (external, cli)"),
            header("x-goog-api-client", "genai-js/1.5.0 gl-node/22.0.0"),
            header("x-stainless-os", "Windows"),
            header("openai-beta", "responses=v1"),
            header("content-type", "application/json"),
            header("accept", "text/event-stream"),
            header("anthropic-beta", "prompt-caching"),
            header("Host", "zenmux.ai"),
            header("content-length", "12"),
            header("cookie", "session=1"),
        ]);
        let chat = Value::Array(auth_headers(&client, "sk-up", CHAT_PATH));
        assert_eq!(
            header_value(&chat, "authorization").as_deref(),
            Some("Bearer sk-up"),
            "网关 Key 不得透传上游"
        );
        assert_eq!(
            header_value(&chat, "user-agent").as_deref(),
            Some("claude-cli/1.0.42 (external, cli)"),
            "原生 Agent 的 User-Agent 必须原样透传，不得改写或注入"
        );
        assert_eq!(
            chat.as_array()
                .expect("array")
                .iter()
                .filter(|h| {
                    h.get("name")
                        .and_then(Value::as_str)
                        .is_some_and(|n| n.eq_ignore_ascii_case("user-agent"))
                })
                .count(),
            1,
            "只保留客户端自带的 User-Agent，不额外注入"
        );
        assert_eq!(
            chat.as_array()
                .expect("array")
                .iter()
                .filter(|h| h.get("name").and_then(Value::as_str) == Some("authorization"))
                .count(),
            1,
            "只保留一个 authorization"
        );
        for gone in [
            "x-api-key",
            "x-goog-api-key",
            "host",
            "content-length",
            "cookie",
        ] {
            assert!(header_value(&chat, gone).is_none(), "{gone} 应被去掉");
        }
        for kept in [
            "content-type",
            "accept",
            "anthropic-beta",
            "openai-beta",
            "x-goog-api-client",
            "x-stainless-os",
        ] {
            assert!(header_value(&chat, kept).is_some(), "{kept} 应保留");
        }
        assert!(
            header_value(&chat, "anthropic-version").is_none(),
            "Chat Completions 请求不加 anthropic-version"
        );

        // 客户端未带 User-Agent 时，插件也不得私自注入
        let bare = Value::Array(auth_headers(
            &json!([header("content-type", "application/json")]),
            "sk-up",
            CHAT_PATH,
        ));
        assert!(header_value(&bare, "user-agent").is_none());

        let gemini = Value::Array(auth_headers(
            &client,
            "sk-up",
            "/v1beta/models/google/gemini-2.5-pro:generateContent",
        ));
        assert_eq!(
            header_value(&gemini, "authorization").as_deref(),
            Some("Bearer sk-up")
        );
        assert_eq!(
            header_value(&gemini, "user-agent").as_deref(),
            Some("claude-cli/1.0.42 (external, cli)")
        );
        assert_eq!(
            header_value(&gemini, "x-goog-api-client").as_deref(),
            Some("genai-js/1.5.0 gl-node/22.0.0")
        );
        assert!(header_value(&gemini, "x-goog-api-key").is_none());
        assert!(header_value(&gemini, "anthropic-version").is_none());

        let messages = Value::Array(auth_headers(&client, "sk-up", MESSAGES_PATH));
        assert_eq!(
            header_value(&messages, "anthropic-version").as_deref(),
            Some(ANTHROPIC_VERSION),
            "缺省补上"
        );
        assert_eq!(
            header_value(&messages, "user-agent").as_deref(),
            Some("claude-cli/1.0.42 (external, cli)")
        );
        let versioned = json!([header("anthropic-version", "2023-01-01")]);
        let messages = Value::Array(auth_headers(&versioned, "sk-up", MESSAGES_PATH));
        assert_eq!(
            header_value(&messages, "anthropic-version").as_deref(),
            Some("2023-01-01"),
            "客户端带了就原样用"
        );
    }

    #[test]
    fn key_outcomes_follow_inference_and_management_error_tables() {
        assert_eq!(
            key_outcome(429, Some("rate_limit"), Some(7_000)),
            ("rate-limited", Some(7_000))
        );
        assert_eq!(
            key_outcome(429, Some("rate_limit"), None),
            ("rate-limited", Some(RATE_LIMIT_RETRY_MS))
        );
        assert_eq!(
            key_outcome(402, Some("quote_exceeded"), None),
            ("rate-limited", None),
            "订阅额度用完：Key 没坏，交给宿主退避"
        );
        assert_eq!(
            key_outcome(402, Some("reject_no_credit"), None).0,
            "rate-limited"
        );
        assert_eq!(
            key_outcome(403, Some("access_denied"), None),
            ("unauthorized", None)
        );
        assert_eq!(
            key_outcome(403, Some("safety_check_failed"), None),
            ("ok", None),
            "内容被安全策略拦截不是 Key 的问题"
        );
        assert_eq!(
            key_outcome(403, None, None),
            ("ok", None),
            "看不出错误类型时不惩罚 Key"
        );
        assert_eq!(key_outcome(401, None, None), ("unauthorized", None));
        assert_eq!(
            key_outcome(404, Some("model_not_available"), None),
            ("ok", None)
        );
        assert_eq!(
            key_outcome(422, Some("provider_unprocessable_entity_error"), None),
            ("ok", None)
        );
        assert_eq!(
            key_outcome(500, Some("provider_error"), None),
            ("transient-error", None)
        );
        assert_eq!(key_outcome(524, None, None), ("transient-error", None));
        assert_eq!(key_outcome(200, None, None), ("ok", None));

        // 管理接口：403 直接视为无效管理 Key，422 限流保留 Retry-After
        assert_eq!(management_key_outcome(401, None), ("unauthorized", None));
        assert_eq!(management_key_outcome(403, None), ("unauthorized", None));
        assert_eq!(
            management_key_outcome(422, Some(9_000)),
            ("rate-limited", Some(9_000))
        );
        assert_eq!(management_key_outcome(422, None), ("rate-limited", None));
        assert_eq!(
            management_key_outcome(429, None),
            ("rate-limited", Some(RATE_LIMIT_RETRY_MS))
        );
        assert_eq!(management_key_outcome(503, None), ("transient-error", None));
    }

    #[test]
    fn error_type_is_read_from_object_or_array_envelope() {
        assert_eq!(
            error_type(br#"{"error":{"code":"403","type":"safety_check_failed","message":"x"}}"#)
                .as_deref(),
            Some("safety_check_failed")
        );
        assert_eq!(
            error_type(br#"[{"error":{"code":403,"type":"access_denied","message":"no"}}]"#)
                .as_deref(),
            Some("access_denied")
        );
        assert_eq!(error_type(b"<html>"), None);
        assert_eq!(error_type(br#"{"error":{"type":42}}"#), None);
        assert_eq!(
            error_type(br#"{"success":false,"message":"API key not provided"}"#),
            None
        );
    }

    #[test]
    fn family_protocol_preferences_follow_magpie_zenmux_rules() {
        assert_eq!(family_preferred_api("google/gemini-2.5-pro"), "gemini");
        assert_eq!(family_preferred_api("google/gemini-4-neon"), "gemini");
        assert_eq!(
            family_preferred_api("google/gemma-4-31b-it"),
            "chat.completions"
        );
        assert_eq!(
            family_preferred_api("anthropic/claude-sonnet-4.5"),
            "messages"
        );
        assert_eq!(family_preferred_api("minimax/minimax-m3"), "messages");
        assert_eq!(family_preferred_api("minimax/minimax-m4"), "messages");
        assert_eq!(
            family_preferred_api("minimax/minimax-m2-her"),
            "chat.completions"
        );
        assert_eq!(family_preferred_api("openai/gpt-5"), "responses");
        assert_eq!(family_preferred_api("openai/gpt-5.3-codex"), "responses");
        assert_eq!(
            family_preferred_api("openai/chatgpt-4o-latest"),
            "responses"
        );
        assert_eq!(family_preferred_api("openai/o3-mini"), "responses");
        assert_eq!(family_preferred_api("openai/o1"), "responses");
        assert_eq!(
            family_preferred_api("deepseek/deepseek-chat"),
            "chat.completions"
        );

        // 在模型声明支持的 API 里按家族偏好回退
        assert_eq!(
            select_preferred_api("openai/gpt-4o", Some(&["chat.completions".to_string()])),
            Some("chat.completions")
        );
        assert_eq!(
            select_preferred_api("google/gemini-3-pro-image", Some(&["gemini".to_string()])),
            Some("gemini")
        );
        assert_eq!(
            select_preferred_api("bfl/flux-3-image", Some(&["imagen".to_string()])),
            None
        );

        assert_eq!(api_to_protocol("chat.completions"), Some("openai"));
        assert_eq!(api_to_protocol("responses"), Some("openai_responses"));
        assert_eq!(api_to_protocol("messages"), Some("anthropic"));
        assert_eq!(api_to_protocol("gemini"), Some("gemini"));
        assert_eq!(api_to_protocol("imagen"), None);

        assert_eq!(
            protocols_for_apis(&["chat.completions".into()]),
            vec!["openai"]
        );
        assert_eq!(
            protocols_for_apis(&["responses".into()]),
            vec!["openai_responses"]
        );
        assert_eq!(
            protocols_for_apis(&[
                "responses".into(),
                "chat.completions".into(),
                "responses".into()
            ]),
            vec!["openai", "openai_responses"]
        );
        assert_eq!(
            protocols_for_apis(&[
                "gemini".into(),
                "messages".into(),
                "responses".into(),
                "chat.completions".into()
            ]),
            vec!["openai", "openai_responses", "anthropic", "gemini"]
        );
    }

    #[test]
    fn catalog_merges_models_with_frontend_details_and_plan_pricing() {
        let models_body = json!({
            "object": "list",
            "data": [
                {
                    "id": "google/gemini-4-neon",
                    "display_name": "Google: Gemini 4 Neon",
                    "input_modalities": ["text", "image", "file"],
                    "output_modalities": ["text"],
                    "capabilities": {"reasoning": true},
                    "context_length": 1048576,
                    "max_tokens": 65536,
                    "pricings": {
                        "prompt": [{"value": 3, "unit": "perMTokens", "currency": "USD"}],
                        "completion": [{"value": 15, "unit": "perMTokens", "currency": "USD"}],
                        "input_cache_read": [{"value": 0.15, "unit": "perMTokens", "currency": "USD"}],
                        "input_cache_write": [{"value": 3.75, "unit": "perMTokens", "currency": "USD"}]
                    }
                },
                {
                    "id": "openai/gpt-5.3-codex",
                    "output_modalities": ["text"],
                    "context_length": 400000
                },
                {
                    "id": "alibaba/happywan",
                    "output_modalities": ["video"]
                },
                {
                    "id": "no-vendor"
                }
            ]
        });
        let details_body = json!({
            "success": true,
            "data": [
                {
                    "slug": "google/gemini-4-neon",
                    "name": "Gemini 4 Neon",
                    "input_modalities": ["text", "image"],
                    "output_modalities": ["text"],
                    "context_length": 1048576,
                    "max_completion_tokens": 65536,
                    "supports_reasoning": 3,
                    "endpoints": [
                        {"suitable_api": "gemini,chat.completions,messages,responses"}
                    ]
                },
                {
                    "slug": "openai/gpt-5.3-codex",
                    "name": "OpenAI: GPT-5.3 Codex",
                    "input_modalities": ["text"],
                    "output_modalities": ["text"],
                    "context_length": 400000,
                    "max_completion_tokens": 128000,
                    "supports_reasoning": 2,
                    "pricing_prompt": "1.25",
                    "pricing_completion": "10",
                    "endpoints": [
                        {"suitable_api": "responses,chat.completions,messages"}
                    ]
                },
                {
                    "slug": "google/gemini-3-pro-image",
                    "name": "Google: Gemini 3 Pro Image",
                    "input_modalities": ["text", "image"],
                    "output_modalities": ["image", "text"],
                    "context_length": 65536,
                    "max_completion_tokens": 8192,
                    "supports_reasoning": 0,
                    "endpoints": [
                        {
                            "suitable_api": "gemini",
                            "variable_pricings": "[{\"feeItemCode\":\"image_output\",\"feeRecords\":[{\"feeRate\":\"0.12\"}]}]"
                        }
                    ]
                },
                {
                    "slug": "bfl/flux-3-image",
                    "name": "Flux 3",
                    "output_modalities": ["image"],
                    "endpoints": [{"suitable_api": "imagen"}]
                }
            ]
        });

        let payg = catalog_models(&models_body, Some(&details_body), &PAYG, None);
        let ids: Vec<&str> = payg.iter().map(|m| m["id"].as_str().expect("id")).collect();
        assert_eq!(
            ids,
            [
                "google/gemini-4-neon",
                "openai/gpt-5.3-codex",
                "google/gemini-3-pro-image",
            ]
        );

        let gemini = &payg[0];
        assert_eq!(gemini["preferred_api"], "gemini");
        assert_eq!(gemini["preferred_protocol"], "gemini");
        assert_eq!(
            gemini["protocols"],
            json!(["openai", "openai_responses", "anthropic", "gemini"])
        );
        assert_eq!(
            gemini["limit"],
            json!({"context": 1048576, "output": 65536})
        );
        assert_eq!(gemini["capabilities"]["reasoning"], true);
        assert_eq!(gemini["capabilities"]["tool_call"], true);
        assert_eq!(gemini["capabilities"]["attachment"], true);
        assert_eq!(
            gemini["cost"],
            json!({"input": 3.0, "output": 15.0, "cache": {"read": 0.15, "write": 3.75}})
        );

        // 从前端详情补齐 max_tokens、display_name、supports_reasoning 与扁平单价
        let codex = &payg[1];
        assert_eq!(codex["display_name"], "OpenAI: GPT-5.3 Codex");
        assert_eq!(codex["preferred_api"], "responses");
        assert_eq!(codex["preferred_protocol"], "openai_responses");
        assert_eq!(
            codex["protocols"],
            json!(["openai", "openai_responses", "anthropic"])
        );
        assert_eq!(codex["limit"], json!({"context": 400000, "output": 128000}));
        assert_eq!(codex["capabilities"]["reasoning"], true);
        assert_eq!(
            codex["cost"],
            json!({"input": 1.25, "output": 10.0, "cache": {}})
        );

        // 仅在前端详情里的 Gemini 图像对话模型：支持 gemini 协议、无 tool_call、因含媒体费不输出 cost
        let img = &payg[2];
        assert_eq!(img["protocols"], json!(["gemini"]));
        assert_eq!(img["capabilities"]["tool_call"], false);
        assert!(img.get("cost").is_none());

        // Builder Plan 不输出单价
        let builder = catalog_models(&models_body, Some(&details_body), &BUILDER, None);
        assert!(builder.iter().all(|m| m.get("cost").is_none()));

        // 白名单过滤
        let filtered = catalog_models(
            &models_body,
            Some(&details_body),
            &BUILDER,
            Some(&["google/gemini-4-neon".to_string()]),
        );
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0]["id"], "google/gemini-4-neon");
        assert!(catalog_models(&models_body, Some(&details_body), &BUILDER, Some(&[])).is_empty());
    }

    #[test]
    fn chat_models_keep_only_text_output_models_when_details_absent() {
        let body = json!({"object": "list", "data": [
            {"id": "anthropic/claude-sonnet-4.5", "output_modalities": ["text"]},
            {"id": "alibaba/happywan", "output_modalities": ["video"]},
            {"id": "openai/text-embedding-3-large", "output_modalities": ["embeddings"]},
            {"id": "openai/gpt-4o-audio-preview", "output_modalities": ["text", "audio"]},
            {"id": "no-modalities"}
        ]});
        let models = chat_models(&body);
        let ids: Vec<&str> = models
            .iter()
            .map(|m| m["id"].as_str().expect("id"))
            .collect();
        assert_eq!(
            ids,
            ["anthropic/claude-sonnet-4.5", "openai/gpt-4o-audio-preview"]
        );
        assert_eq!(models[0]["preferred_api"], "messages");
        assert!(models[0].get("supported_apis").is_none());
        assert!(chat_models(&json!({})).is_empty());
        assert!(chat_models(&json!({"data": "oops"})).is_empty());
    }

    #[test]
    fn pricing_rejects_tiered_conditional_or_media_fees() {
        // 条件阶梯价不可表示为单一单价
        let tiered = json!({
            "prompt": [
                {"value": 2, "unit": "perMTokens", "currency": "USD", "conditions": {"prompt_tokens": {"lte": 128000}}},
                {"value": 4, "unit": "perMTokens", "currency": "USD", "conditions": {"prompt_tokens": {"gt": 128000}}}
            ],
            "completion": [{"value": 10, "unit": "perMTokens", "currency": "USD"}]
        });
        assert!(model_cost(Some(&tiered), None, &[]).is_none());

        // 5 分钟与 1 小时缓存写入价格不同 → 不可表示
        let split_cache = json!({
            "prompt": [{"value": 3, "unit": "perMTokens", "currency": "USD"}],
            "completion": [{"value": 15, "unit": "perMTokens", "currency": "USD"}],
            "input_cache_write_5_min": [{"value": 3.75, "unit": "perMTokens", "currency": "USD"}],
            "input_cache_write_1_h": [{"value": 6.0, "unit": "perMTokens", "currency": "USD"}]
        });
        assert!(model_cost(Some(&split_cache), None, &[]).is_none());

        // 只有 5 分钟缓存写入价时可以表示
        let single_cache = json!({
            "prompt": [{"value": 3, "unit": "perMTokens", "currency": "USD"}],
            "completion": [{"value": 15, "unit": "perMTokens", "currency": "USD"}],
            "input_cache_write_5_min": [{"value": 3.75, "unit": "perMTokens", "currency": "USD"}]
        });
        assert_eq!(
            model_cost(Some(&single_cache), None, &[]),
            Some(json!({"input": 3.0, "output": 15.0, "cache": {"write": 3.75}}))
        );
    }

    #[test]
    fn allowlist_settings_are_parsed_and_validated() {
        assert_eq!(parse_allowlist(&json!({}), &BUILDER).expect("empty"), None);
        assert_eq!(
            parse_allowlist(
                &json!({"builder": {"models": ["google/gemini-2.5-pro", "anthropic/claude-sonnet-4.5"]}}),
                &BUILDER
            )
            .expect("builder"),
            Some(vec![
                "google/gemini-2.5-pro".to_string(),
                "anthropic/claude-sonnet-4.5".to_string(),
            ])
        );
        assert_eq!(
            parse_allowlist(&json!({"zenmux-payg": {"models": []}}), &PAYG).expect("empty list"),
            Some(vec![])
        );
        assert!(parse_allowlist(&json!({"builder": {"models": ["bad-id"]}}), &BUILDER).is_err());
        assert!(parse_allowlist(&json!({"builder": {"models": "nope"}}), &BUILDER).is_err());
    }

    #[test]
    fn quota_views_normalize_management_responses() {
        let data = json!({
            "plan": {"tier": "ultra", "amount_usd": 200, "interval": "month", "expires_at": "2026-04-12T08:26:56.000Z"},
            "currency": "usd",
            "base_usd_per_flow": 0.03283,
            "effective_usd_per_flow": 0.03283,
            "account_status": "healthy",
            "quota_5_hour": {
                "usage_percentage": 0.0715, "resets_at": "2026-03-24T08:35:09.000Z", "remaining_resets": 1,
                "max_flows": 800, "used_flows": 57.2, "remaining_flows": 742.8,
                "used_value_usd": 1.88, "max_value_usd": 26.27
            },
            "quota_7_day": {
                "usage_percentage": 0.0673, "resets_at": "2026-03-26T02:15:05.000Z",
                "max_flows": 6182, "used_flows": 416.11, "remaining_flows": 5765.89,
                "used_value_usd": 13.66, "max_value_usd": 202.99
            },
            "quota_monthly": {"max_flows": 34560, "max_value_usd": 1134.33}
        });
        let builder = quota_view(&BUILDER, &data).expect("builder");
        assert_eq!(builder["plan"], "zenmux-builder");
        assert_eq!(builder["label"], "ZenMux Builder Plan");
        assert_eq!(builder["tier"], "ultra");
        assert_eq!(builder["unit"], "Flows");
        assert_eq!(builder["account_status"], "healthy");
        assert_eq!(builder["healthy"], true);
        assert!(builder.get("warning").is_none());
        assert_eq!(builder["expires_at"], "2026-04-12T08:26:56.000Z");
        let w = builder["windows"].as_array().expect("windows");
        assert_eq!(w.len(), 3);
        assert_eq!(w[0]["name"], "5 小时");
        assert_eq!(w[0]["remaining_resets"], 1);
        assert!((w[0]["usage_percent"].as_f64().expect("pct") - 7.15).abs() < 1e-6);
        assert_eq!(w[1]["name"], "7 天");
        assert!((w[1]["usage_percent"].as_f64().expect("pct") - 6.73).abs() < 1e-6);
        assert_eq!(
            w[2],
            json!({"name": "本月", "used": null, "limit": 34560.0, "resets_at": null})
        );

        // 非健康账户带 warning（覆盖官方文档全部异常状态），且缺 usage_percentage 时按 used/limit 计算百分比
        for status in ["monitored", "abusive", "suspended", "banned"] {
            let mut unhealthy_data = data.clone();
            unhealthy_data["account_status"] = json!(status);
            unhealthy_data["quota_5_hour"]
                .as_object_mut()
                .expect("obj")
                .remove("usage_percentage");
            let unhealthy = quota_view(&BUILDER, &unhealthy_data).expect("unhealthy");
            assert_eq!(unhealthy["healthy"], false, "{status}");
            assert_eq!(unhealthy["account_status"], status);
            assert!(unhealthy["warning"].as_str().is_some_and(|s| !s.is_empty()));
            assert!(
                (unhealthy["windows"][0]["usage_percent"]
                    .as_f64()
                    .expect("pct")
                    - (57.2 / 800.0 * 100.0))
                    .abs()
                    < 1e-6
            );
        }

        // Free 套餐：无 expires_at / 窗口尚未启动（resets_at 为 null）/ remaining_resets 为 0 / 无有效月度上限
        let free_data = json!({
            "plan": {"tier": "free", "amount_usd": 0, "interval": "month", "expires_at": null},
            "currency": "usd",
            "account_status": "healthy",
            "quota_5_hour": {"usage_percentage": 0.0, "resets_at": null, "remaining_resets": 0, "max_flows": 5, "used_flows": 0},
            "quota_7_day": {"usage_percentage": 0.0, "resets_at": null, "max_flows": 20, "used_flows": 0},
            "quota_monthly": {"max_flows": 0}
        });
        let free = quota_view(&BUILDER, &free_data).expect("free");
        assert_eq!(free["tier"], "free");
        assert_eq!(free["healthy"], true);
        assert!(free["expires_at"].is_null());
        let fw = free["windows"].as_array().expect("free windows");
        assert_eq!(fw.len(), 2, "月度 max_flows == 0 时不展示冗余本月上限行");
        assert!(fw[0]["resets_at"].is_null());
        assert_eq!(fw[0]["remaining_resets"], 0);

        // 空白 tier / 非法 usage_percentage / 缺窗口一律拒绝
        assert!(quota_view(&BUILDER, &json!({"plan": {"tier": "   "}})).is_err());
        let mut bad_pct = data.clone();
        bad_pct["quota_5_hour"]["usage_percentage"] = json!(-0.1);
        assert!(quota_view(&BUILDER, &bad_pct).is_err());
        let err = quota_view(&BUILDER, &json!({"plan": {"tier": "pro"}})).expect_err("缺窗口");
        assert_eq!(err.code, "internal");
        assert!(quota_view(&BUILDER, &Value::Null).is_err());

        // PAYG 余额校验 currency == "usd"（大小写不敏感）且允许有限负数透支并标记告警
        let payg = quota_view(
            &PAYG,
            &json!({"currency": "usd", "total_credits": 482.74, "top_up_credits": 35.0, "bonus_credits": 447.74}),
        )
        .expect("payg");
        assert_eq!(
            payg,
            json!({
                "plan": "zenmux-payg", "label": "ZenMux Pay As You Go", "currency": "usd",
                "balance": 482.74, "display": "$482.7400", "top_up": 35.0, "bonus": 447.74, "windows": []
            })
        );
        let payg_upper = quota_view(&PAYG, &json!({"currency": "USD", "total_credits": 12.5}))
            .expect("uppercase USD");
        assert_eq!(payg_upper["currency"], "usd");
        assert_eq!(payg_upper["display"], "$12.5000");
        assert!(payg_upper["top_up"].is_null());
        assert!(payg_upper["bonus"].is_null());

        let overdraft = quota_view(&PAYG, &json!({"currency": "usd", "total_credits": -1.25}))
            .expect("overdraft");
        assert_eq!(overdraft["balance"], -1.25);
        assert_eq!(overdraft["display"], "-$1.2500");
        assert_eq!(overdraft["healthy"], false);
        assert!(
            overdraft["warning"]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty())
        );
        assert!(quota_view(&PAYG, &json!({"currency": "usd"})).is_err());
        assert!(quota_view(&PAYG, &json!({"currency": "cny", "total_credits": 10.0})).is_err());
        assert!(quota_view(&PAYG, &json!({"total_credits": 10.0})).is_err());
    }

    #[test]
    fn describe_renders_a_valid_form_settings_page() {
        let page = describe();
        let layout: PageLayout = serde_json::from_value(page["layout"].clone()).expect("layout");
        validate_layout(&layout).expect("layout 合法");
        let nodes: Vec<DeclNode> = serde_json::from_value(page["nodes"].clone()).expect("nodes");
        assert!(nodes.iter().map(DeclNode::node_count).sum::<usize>() <= MAX_NODES);
        for node in &nodes {
            validate_tree(node).expect("节点树合法");
            // 表格每行的列数必须与表头一致：`validate_tree` 只管形状，行列对齐留给渲染层
            if let DeclNode::Section { children, .. } = node {
                for child in children {
                    if let DeclNode::Table { columns, rows } = child {
                        assert!(!rows.is_empty(), "{node:?}：空表格");
                        for row in rows {
                            assert_eq!(row.len(), columns.len(), "{row:?}");
                        }
                    }
                }
            }
        }
        // zenpie-decl 1.1 增量 config_schema 自查：确保字段键与 Secret pool 符合宿主校验不变量
        let schema = page["config_schema"]
            .as_object()
            .expect("config_schema 存在");
        assert_eq!(schema["module"], "default");
        let fields = schema["fields"].as_array().expect("fields array");
        assert_eq!(fields.len(), 3);
        let is_safe_key = |k: &str| {
            let b = k.as_bytes();
            (1..=64).contains(&b.len())
                && b[0].is_ascii_alphanumeric()
                && b.iter()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.'))
        };
        let is_safe_pool = |p: &str| {
            let b = p.as_bytes();
            (1..=64).contains(&b.len())
                && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
                && b.iter().all(|c| {
                    c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'-' | b'.')
                })
        };
        let mut pools = Vec::new();
        for f in fields {
            let key = f["key"].as_str().expect("field key");
            assert!(is_safe_key(key), "非法字段键 {key}");
            assert_eq!(f["kind"]["type"], "secret");
            let pool = f["kind"]["pool"].as_str().expect("secret pool");
            assert!(is_safe_pool(pool), "非法 KeyPool 名称 {pool}");
            assert_eq!(f["required"], false);
            pools.push(pool);
        }
        assert_eq!(pools, [BUILDER.id, PAYG.id, MANAGEMENT_POOL]);

        let text = page.to_string();
        for expected in [
            "zenmux-builder",
            "zenmux-payg",
            "provider-zenmux/zenmux-management",
            "sk-mg-v1-",
            "sk-mgmt-",
            MANAGEMENT_CONSOLE_URL,
            CHAT_URL,
            RESPONSES_URL,
            MESSAGES_URL,
            GEMINI_BASE,
        ] {
            assert!(text.contains(expected), "设置页应提到 {expected}");
        }
    }

    #[test]
    fn manifest_self_check_passes_stage0_and_decl_exposes_management_pool() {
        let manifest_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("plugin.toml");
        let raw = std::fs::read_to_string(&manifest_path).expect("读取 plugin.toml");
        let manifest = zenpie_host::Manifest::parse(&raw).expect("解析 plugin.toml");
        manifest
            .validate(&zenpie_host::HostPolicy::default())
            .expect("plugin.toml 通过 Stage 0 校验");
        assert_eq!(manifest.id, "provider-zenmux");
        assert_eq!(manifest.license.as_deref(), Some("MIT"));
        assert_eq!(manifest.capabilities.http_allow_hosts, vec!["zenmux.ai"]);
        assert!(!raw.contains("[[key_pools]]"));

        let ui = describe();
        let ui_text = serde_json::to_string(&ui).expect("json");
        assert!(ui_text.contains("zenmux-management"));
        assert!(ui_text.contains("sk-mg-v1-"));
    }

    #[test]
    fn passthrough_paths_and_catalog_metadata_are_preserved() {
        assert_eq!(
            upstream_url(EMBEDDINGS_PATH).as_deref(),
            Some(EMBEDDINGS_URL)
        );
        assert_eq!(upstream_url(RERANK_PATH).as_deref(), Some(RERANK_URL));
        assert_eq!(upstream_url(SYSTEMONE_PATH).as_deref(), Some(SYSTEMONE_URL));
        assert_eq!(upstream_url("/v1/embeddings?foo=1"), None);

        let client = json!([
            header("x-api-key", "zpk_gateway_key"),
            header("content-type", "application/json"),
            header("User-Agent", "zenpie-rag/1.0"),
        ]);
        for path in [EMBEDDINGS_PATH, RERANK_PATH, SYSTEMONE_PATH] {
            let hdrs = Value::Array(auth_headers(&client, "sk-ai-v1-up", path));
            assert_eq!(
                header_value(&hdrs, "authorization").as_deref(),
                Some("Bearer sk-ai-v1-up")
            );
            assert!(header_value(&hdrs, "x-api-key").is_none());
            assert!(header_value(&hdrs, "anthropic-version").is_none());
            assert_eq!(
                header_value(&hdrs, "user-agent").as_deref(),
                Some("zenpie-rag/1.0")
            );
        }

        let models_body = json!({
            "object": "list",
            "data": [
                {"id": "openai/text-embedding-3-large", "output_modalities": ["embeddings"]},
                {"id": "baai/bge-reranker-v2-m3", "output_modalities": ["rerank"]},
                {"id": "typesafe/jev-router-v1", "output_modalities": ["decision"]},
                {"id": "alibaba/happywan", "output_modalities": ["video"]}
            ]
        });
        let details_body = json!({
            "success": true,
            "data": [
                {
                    "slug": "openai/text-embedding-3-large",
                    "name": "OpenAI: Text Embedding 3 Large",
                    "output_modalities": ["embeddings"],
                    "supports_reasoning": 1,
                    "endpoints": [{"suitable_api": "embeddings"}]
                },
                {
                    "slug": "baai/bge-reranker-v2-m3",
                    "name": "BAAI: BGE Reranker v2 M3",
                    "endpoints": [{"suitable_api": "rerank"}]
                },
                {
                    "slug": "typesafe/jev-router-v1",
                    "name": "TypeSafe: Jev Router v1",
                    "output_modalities": ["decision"],
                    "endpoints": [{"suitable_api": "decisions"}]
                }
            ]
        });

        let out = catalog_models(&models_body, Some(&details_body), &PAYG, None);
        assert_eq!(out.len(), 3);
        assert_eq!(out[0]["id"], "openai/text-embedding-3-large");
        assert_eq!(out[0]["protocols"], json!(["embeddings"]));
        assert_eq!(out[0]["supported_apis"], json!(["embeddings"]));
        assert_eq!(out[0]["preferred_protocol"], "embeddings");
        assert_eq!(out[0]["capabilities"]["reasoning"], false);
        assert!(out[0].get("reasoning_efforts").is_none());

        assert_eq!(out[1]["id"], "baai/bge-reranker-v2-m3");
        assert_eq!(out[1]["protocols"], json!(["rerank"]));
        assert_eq!(out[1]["supported_apis"], json!(["rerank"]));

        assert_eq!(out[2]["id"], "typesafe/jev-router-v1");
        assert_eq!(out[2]["protocols"], json!(["systemone"]));
        assert_eq!(out[2]["supported_apis"], json!(["decisions"]));

        // 详情接口离线时仍保留 `/api/v1/models` 中的透传模型
        let offline = catalog_models(&models_body, None, &BUILDER, None);
        assert_eq!(offline.len(), 3);
        assert_eq!(offline[0]["protocols"], json!(["embeddings"]));
        assert_eq!(offline[1]["protocols"], json!(["rerank"]));
        assert_eq!(offline[2]["protocols"], json!(["systemone"]));
    }
}
