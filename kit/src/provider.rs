//! 多模型供应商插件共用的纯函数：路径判定、鉴权请求头组装、KeyPool 回报、
//! 模型白名单解析、目录字段归一化与 API Key 鉴权描述符构造。

pub mod oauth;
pub mod simple;

pub use simple::SimpleProviderSpec;

use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;

use crate::{STRIPPED_HEADERS, canonical_supported_api, header, header_value, without_headers};

/// 网关 Anthropic Messages 对话入口。
pub const MESSAGES_PATH: &str = "/v1/messages";
/// 网关 Anthropic Token 计数入口。
pub const COUNT_TOKENS_PATH: &str = "/v1/messages/count_tokens";
/// 默认上游 `anthropic-version` 请求头。
pub const DEFAULT_ANTHROPIC_VERSION: &str = "2023-06-01";

/// 推理接口是否仅允许 `POST`。
pub fn is_post_only(method: &str) -> bool {
    method.eq_ignore_ascii_case("POST")
}

/// 判断给定 HTTP 方法是否允许访问指定网关路径。
///
/// - `/v1/videos/*`（状态轮询与视频流下载）仅允许 `GET`；
/// - `/v1/images/generations`、`/v1/images/edits`、`/v1/videos` 仅允许 `POST`；
/// - 其余路径允许 `POST` 或 `GET`。
pub fn is_allowed_inference_method(method: &str, gateway_path: &str) -> bool {
    let path = gateway_path.split('?').next().unwrap_or(gateway_path);
    if path.starts_with("/v1/videos/") {
        return method.eq_ignore_ascii_case("GET");
    }
    if matches!(
        path,
        "/v1/images/generations" | "/v1/images/edits" | "/v1/videos"
    ) {
        return method.eq_ignore_ascii_case("POST");
    }
    method.eq_ignore_ascii_case("POST") || method.eq_ignore_ascii_case("GET")
}

/// 判断网关路径是否属于 Anthropic 兼容接口（`/v1/messages` 或 `/v1/messages/count_tokens`）。
pub fn is_anthropic_path(gateway_path: &str) -> bool {
    let path = gateway_path.split('?').next().unwrap_or(gateway_path);
    matches!(path, MESSAGES_PATH | COUNT_TOKENS_PATH)
}

/// 判断路径是否为 Google Gemini 原生协议入口。
pub fn is_gemini_native_path(path: &str) -> bool {
    path == "/v1beta/models"
        || path.starts_with("/v1beta/models?")
        || path.starts_with("/v1beta/models/")
        || path.starts_with("/v1/models/")
        || path.starts_with("/v1beta/publishers/")
        || path.starts_with("/v1/publishers/")
}

/// 取 Gemini 原生根地址（剥离尾部 `/` 以及 `/v1beta/openai`、`/v1beta` 或 `/v1`）。
pub fn gemini_api_root(base_url: &str) -> &str {
    let trimmed = base_url.trim().trim_end_matches('/');
    trimmed
        .strip_suffix("/v1beta/openai")
        .or_else(|| trimmed.strip_suffix("/v1beta"))
        .or_else(|| trimmed.strip_suffix("/v1"))
        .unwrap_or(trimmed)
}

/// 检查 URL 是否指向本机回环地址（`localhost`、`127.0.0.1` 或 `::1`），供自定义接口展示 SSRF 告警。
pub fn is_loopback_url(url: &str) -> bool {
    let host = crate::catalog::url_host_lower(url);
    host == "localhost" || host == "127.0.0.1" || host == "::1"
}

pub fn normalize_http_base_url(raw: &str, label: &str) -> Result<String, PluginError> {
    let parsed =
        crate::net::validate_user_http_url(raw, 2048, label).map_err(PluginError::invalid_input)?;
    if parsed.path_and_query.contains('?') {
        return Err(PluginError::invalid_input(format!(
            "{label} 不能包含查询参数 `?`"
        )));
    }
    Ok(raw.trim().trim_end_matches('/').to_string())
}

/// 组装 Bearer 鉴权转发头：剥离客户端凭据与逐跳头（保留 `User-Agent` 等业务头）并写入 `Authorization: Bearer <key>`。
pub fn bearer_auth_headers(client_headers: &Value, api_key: &str) -> Vec<Value> {
    let mut headers = without_headers(client_headers, STRIPPED_HEADERS);
    headers.push(header("authorization", &format!("Bearer {api_key}")));
    headers
}

/// 组装 Anthropic 鉴权转发头：剥离客户端凭据与逐跳头，写入 `x-api-key` 并在缺失时补全 `anthropic-version`。
pub fn anthropic_auth_headers(
    client_headers: &Value,
    api_key: &str,
    anthropic_version: &str,
) -> Vec<Value> {
    let mut headers = without_headers(client_headers, STRIPPED_HEADERS);
    headers.push(header("x-api-key", api_key));
    if header_value(client_headers, "anthropic-version").is_none() {
        headers.push(header("anthropic-version", anthropic_version));
    }
    headers
}

/// 组装 Google Gemini 原生协议鉴权转发头：剥离客户端凭据与逐跳头并写入 `x-goog-api-key`。
pub fn gemini_native_auth_headers(client_headers: &Value, api_key: &str) -> Vec<Value> {
    let mut headers = without_headers(client_headers, STRIPPED_HEADERS);
    headers.push(header("x-goog-api-key", api_key));
    headers
}

/// 按网关路径组装双协议转发头：Anthropic 路径写 `x-api-key` + 默认 `anthropic-version`，其余写 `Bearer`。
pub fn auth_headers_for_path(
    client_headers: &Value,
    api_key: &str,
    gateway_path: &str,
    anthropic_version: &str,
) -> Vec<Value> {
    if is_anthropic_path(gateway_path) {
        anthropic_auth_headers(client_headers, api_key, anthropic_version)
    } else {
        bearer_auth_headers(client_headers, api_key)
    }
}

/// 校验网关路径可安全拼到上游地址后面：以 `/` 开头，不含 `#`、控制字符、空段、`.`/`..` 段与编码过的分隔符。
pub fn is_safe_gateway_path(gateway_path: &str) -> bool {
    if gateway_path.is_empty()
        || !gateway_path.starts_with('/')
        || gateway_path.contains('#')
        || gateway_path.bytes().any(|b| b <= 0x20 || b == 0x7f)
    {
        return false;
    }
    let path_only = gateway_path.split('?').next().unwrap_or(gateway_path);
    if path_only.contains("//") {
        return false;
    }
    let lower = path_only.to_ascii_lowercase();
    if lower.contains("%2f..") || lower.contains("..%2f") {
        return false;
    }
    !path_only.split('/').any(|seg| {
        seg == "."
            || seg == ".."
            || seg.eq_ignore_ascii_case("%2e")
            || seg.eq_ignore_ascii_case("%2e%2e")
    })
}

/// 将网关路径（忽略查询串、拒绝 `#` 片段）按路由表映射到固定上游地址。
pub fn match_upstream_url<'a>(gateway_path: &str, routes: &[(&str, &'a str)]) -> Option<&'a str> {
    if gateway_path.contains('#') {
        return None;
    }
    let path = gateway_path.split('?').next().unwrap_or(gateway_path);
    routes
        .iter()
        .find(|(route, _)| *route == path)
        .map(|(_, url)| *url)
}

/// 聚合供应商通用路径路由：Gemini 原生路径拼接 `gemini_base`，其余按固定路由表映射。
pub fn resolve_aggregator_url(
    gateway_path: &str,
    gemini_base: &str,
    routes: &[(&str, &str)],
) -> Option<String> {
    if !is_safe_gateway_path(gateway_path) {
        return None;
    }
    if is_valid_gemini_gateway_path(gateway_path) {
        return Some(crate::join_url(gemini_base, gateway_path));
    }
    match_upstream_url(gateway_path, routes).map(str::to_string)
}

/// 在 [`is_safe_gateway_path`] 基础上校验 Gemini 原生路径：不能以 `/` 结尾，`models/` 后必须紧跟非空且不以 `:` 开头的模型 ID。
pub fn is_valid_gemini_gateway_path(gateway_path: &str) -> bool {
    if !is_safe_gateway_path(gateway_path) || !is_gemini_native_path(gateway_path) {
        return false;
    }
    let path_only = gateway_path.split('?').next().unwrap_or(gateway_path);
    if path_only.ends_with('/') {
        return false;
    }
    if let Some(rest) = path_only
        .strip_prefix("/v1beta/models/")
        .or_else(|| path_only.strip_prefix("/v1/models/"))
    {
        return !rest.is_empty() && !rest.starts_with(':');
    }
    true
}

/// Gemini 原生路径走 [`gemini_native_auth_headers`]，其余路径走 [`auth_headers_for_path`]。
pub fn gemini_or_path_auth_headers(
    client_headers: &Value,
    api_key: &str,
    gateway_path: &str,
    anthropic_version: &str,
) -> Vec<Value> {
    if is_gemini_native_path(gateway_path) {
        gemini_native_auth_headers(client_headers, api_key)
    } else {
        auth_headers_for_path(client_headers, api_key, gateway_path, anthropic_version)
    }
}

/// 所有路径都带 `Bearer`；Anthropic 路径额外附带 `x-api-key` 与默认 `anthropic-version`。
pub fn bearer_plus_anthropic_auth_headers(
    client_headers: &Value,
    api_key: &str,
    gateway_path: &str,
    anthropic_version: &str,
) -> Vec<Value> {
    let mut headers = without_headers(client_headers, STRIPPED_HEADERS);
    if is_anthropic_path(gateway_path) {
        headers.push(header("x-api-key", api_key));
        if header_value(client_headers, "anthropic-version").is_none() {
            headers.push(header("anthropic-version", anthropic_version));
        }
    }
    headers.push(header("authorization", &format!("Bearer {api_key}")));
    headers
}

/// 上游状态码 → KeyPool 回报 `(outcome, retry_after_ms)`，在 429 缺少 `Retry-After` 时使用给定默认退避毫秒数。
pub fn key_outcome_with_default_retry(
    status: u16,
    retry_after_ms: Option<u64>,
    default_429_ms: u64,
) -> (&'static str, Option<u64>) {
    match status {
        401 | 403 => ("unauthorized", None),
        402 => ("quota-exhausted", retry_after_ms),
        429 => (
            "rate-limited",
            Some(retry_after_ms.unwrap_or(default_429_ms)),
        ),
        500..=599 => ("transient-error", None),
        _ => ("ok", None),
    }
}

/// 读取对象中指定键的非空裁剪字符串。
pub fn non_empty_str<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// 读取正整数 `u64` 字段，缺失或 `0` 时返回 `fallback`。
pub fn positive_u64(value: Option<&Value>, fallback: u64) -> u64 {
    value
        .and_then(Value::as_u64)
        .filter(|&n| n > 0)
        .unwrap_or(fallback)
}

/// 校验非空且仅含可见 ASCII 字符的模型 ID。
pub fn is_valid_model_id(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|b| b.is_ascii_graphic())
}

/// 归一化模型 `reasoning_efforts` 列表（小写去重并忽略空白项）。
pub fn normalize_efforts(val: Option<&Value>) -> Vec<String> {
    let Some(arr) = val.and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in arr {
        let Some(raw) = item.as_str() else {
            continue;
        };
        let norm = raw.trim().to_ascii_lowercase();
        if !norm.is_empty() && !out.contains(&norm) {
            out.push(norm);
        }
    }
    out
}

/// 将静态 `supported_apis` 切片映射为插件目录规范对话协议列表。
pub fn protocols_for_apis(apis: &[&str]) -> Vec<&'static str> {
    let mut out = Vec::new();
    if apis.contains(&"chat.completions") {
        out.push("openai");
    }
    if apis.contains(&"responses") {
        out.push("openai_responses");
    }
    if apis.contains(&"messages") {
        out.push("anthropic");
    }
    out
}

/// 宽容解析设置里的 `models` 白名单数组（非数组或空数组返回 `None`，表示不过滤）。
pub fn parse_simple_allowlist(settings_val: &Value) -> Option<Vec<String>> {
    let arr = settings_val.get("models").and_then(Value::as_array)?;
    let list: Vec<String> = arr
        .iter()
        .filter_map(Value::as_str)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    (!list.is_empty()).then_some(list)
}

/// 严格解析单/多渠道设置中的 `models` 白名单（支持按 `section_keys` 作用域覆盖与可选顶层回退）。
///
/// 未配置或为 `null` 返回 `Ok(None)`（不过滤）；显式传入空数组 `[]` 返回 `Ok(Some(vec![]))`（允许调用方短路返回空目录）。
pub fn parse_scoped_allowlist(
    settings: &Value,
    plugin_id: &str,
    section_keys: &[&str],
    fallback_top_level: bool,
    id_valid: fn(&str) -> bool,
    invalid_item_msg: &str,
) -> Result<Option<Vec<String>>, PluginError> {
    if settings.is_null() {
        return Ok(None);
    }
    let Some(obj) = settings.as_object() else {
        return Err(PluginError::invalid_input(format!(
            "{plugin_id} 设置必须是 JSON 对象"
        )));
    };
    let mut models_val = None;
    for key in section_keys {
        if let Some(section) = obj.get(*key) {
            let Some(sec_obj) = section.as_object() else {
                return Err(PluginError::invalid_input(format!(
                    "`{key}` 设置必须是 JSON 对象"
                )));
            };
            if let Some(val) = sec_obj.get("models") {
                models_val = Some(val);
                break;
            }
        }
    }
    if models_val.is_none() && fallback_top_level {
        models_val = obj.get("models");
    }
    let Some(val) = models_val else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    let Some(arr) = val.as_array() else {
        return Err(PluginError::invalid_input(
            "`models` 必须是模型 ID 字符串数组",
        ));
    };
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(id) = item.as_str().map(str::trim).filter(|s| id_valid(s)) else {
            return Err(PluginError::invalid_input(invalid_item_msg));
        };
        out.push(id.to_string());
    }
    Ok(Some(out))
}

/// 为纯透传模型（`embeddings` / `rerank` / `systemone`）写入统一目录字段并剥离对话/思考字段。
pub fn apply_pure_passthrough_metadata(
    obj: &mut Map<String, Value>,
    extracted_protos: &[String],
    extracted_apis: &[String],
) {
    let pref_proto = extracted_protos
        .first()
        .map(String::as_str)
        .unwrap_or("embeddings");
    let pref_api = canonical_supported_api(pref_proto).unwrap_or("embeddings");
    obj.insert(
        "capabilities".into(),
        json!({"reasoning": false, "tool_call": false, "supports_images": false}),
    );
    obj.remove("reasoning_efforts");
    obj.remove("default_reasoning_effort");
    obj.remove("web_search");
    if !obj.get("supported_apis").is_some_and(Value::is_array) && !extracted_apis.is_empty() {
        obj.insert("supported_apis".into(), json!(extracted_apis));
    }
    obj.insert("protocols".into(), json!(extracted_protos));
    obj.insert("preferred_api".into(), json!(pref_api));
    obj.insert("preferred_protocol".into(), json!(pref_proto));
}

/// 结构化登录方式描述符（供桌面端登录弹窗动态渲染，消除硬编码标签）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthMethodSpec {
    /// 传给 `provider.authorize` 的 `method` 标识符（如 `"api_key"`、`"device_code"`、`"bigmodel"`）。
    pub id: String,
    /// 面向用户的展示名称（如 `"设备码登录"`、`"智谱 BigModel 账号"`）。
    pub label: String,
    /// 可选交互流类别（`"api_key"` / `"device_code"` / `"oauth"` / `"pkce"`）。
    pub flow: Option<String>,
}

impl AuthMethodSpec {
    /// 构造标准认证方式条目。
    pub fn new(id: impl Into<String>, label: impl Into<String>, flow: Option<&str>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            flow: flow.map(str::to_string),
        }
    }

    /// 常见 API Key 登录方式快捷构造。
    pub fn api_key() -> Self {
        Self::new("api_key", "API 密钥", Some("api_key"))
    }

    /// 常见设备码登录方式快捷构造。
    pub fn device_code(label: &str) -> Self {
        Self::new("device_code", label, Some("device_code"))
    }

    /// 转为规范 JSON 对象。
    pub fn to_json(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("id".into(), json!(self.id));
        obj.insert("label".into(), json!(self.label));
        if let Some(f) = &self.flow {
            obj.insert("flow".into(), json!(f));
        }
        Value::Object(obj)
    }
}

/// 附加命名 KeyPool 描述符（如独立管理密钥 / 配额密钥池）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtraPoolSpec {
    pub pool: String,
    pub label: String,
    pub description: Option<String>,
    pub purpose: Option<String>,
    pub optional: bool,
    pub prefixes: Vec<String>,
    pub console_url: Option<String>,
}

impl ExtraPoolSpec {
    /// 转为规范 JSON 对象。
    pub fn to_json(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("pool".into(), json!(self.pool));
        obj.insert("label".into(), json!(self.label));
        if let Some(d) = &self.description {
            obj.insert("description".into(), json!(d));
        }
        if let Some(p) = &self.purpose {
            obj.insert("purpose".into(), json!(p));
        }
        obj.insert("optional".into(), json!(self.optional));
        if !self.prefixes.is_empty() {
            obj.insert("prefixes".into(), json!(self.prefixes));
        }
        if let Some(u) = &self.console_url {
            obj.insert("console_url".into(), json!(u));
        }
        Value::Object(obj)
    }
}

/// 统一 `provider#list-providers` 条目构建器，消除各插件字段漂移与宿主硬编码。
#[derive(Debug, Clone)]
pub struct ProviderDescriptor {
    obj: Map<String, Value>,
}

impl ProviderDescriptor {
    /// 构造必填核心字段：`id`、`name`、`kind`、`protocols`、`auth`、`quota_supported`。
    pub fn new(
        id: impl Into<String>,
        name: impl Into<String>,
        kind: impl Into<String>,
        protocols: &[&str],
        auth: &[&str],
        quota_supported: bool,
    ) -> Self {
        let mut obj = Map::new();
        obj.insert("id".into(), json!(id.into()));
        obj.insert("name".into(), json!(name.into()));
        obj.insert("kind".into(), json!(kind.into()));
        obj.insert("protocols".into(), json!(protocols));
        obj.insert("auth".into(), json!(auth));
        obj.insert("quota_supported".into(), json!(quota_supported));
        Self { obj }
    }

    pub fn brand_label(mut self, label: impl Into<String>) -> Self {
        self.obj.insert("brand_label".into(), json!(label.into()));
        self
    }

    pub fn short_label(mut self, label: impl Into<String>) -> Self {
        self.obj.insert("short_label".into(), json!(label.into()));
        self
    }

    pub fn aliases(mut self, aliases: &[&str]) -> Self {
        if !aliases.is_empty() {
            self.obj.insert("aliases".into(), json!(aliases));
        }
        self
    }

    pub fn default_base_url(mut self, url: impl Into<String>) -> Self {
        let u = url.into();
        if !u.trim().is_empty() {
            self.obj.insert("default_base_url".into(), json!(u));
        }
        self
    }

    pub fn region(mut self, region: impl Into<String>) -> Self {
        let r = region.into();
        if !r.trim().is_empty() {
            self.obj.insert("region".into(), json!(r));
        }
        self
    }

    pub fn plan(mut self, plan: impl Into<String>, plan_label: impl Into<String>) -> Self {
        self.obj.insert("plan".into(), json!(plan.into()));
        self.obj
            .insert("plan_label".into(), json!(plan_label.into()));
        self
    }

    pub fn key_prefixes(mut self, prefixes: &[&str]) -> Self {
        if !prefixes.is_empty() {
            self.obj.insert("key_prefixes".into(), json!(prefixes));
        }
        self
    }

    pub fn console_url(mut self, url: impl Into<String>) -> Self {
        let u = url.into();
        if !u.trim().is_empty() {
            self.obj.insert("console_url".into(), json!(u));
        }
        self
    }

    pub fn auth_methods(mut self, methods: &[AuthMethodSpec]) -> Self {
        if !methods.is_empty() {
            self.obj.insert(
                "auth_methods".into(),
                Value::Array(methods.iter().map(AuthMethodSpec::to_json).collect()),
            );
        }
        self
    }

    pub fn quota_pool(mut self, pool: impl Into<String>) -> Self {
        self.obj.insert("quota_pool".into(), json!(pool.into()));
        self
    }

    pub fn extra_pools(mut self, pools: &[ExtraPoolSpec]) -> Self {
        if !pools.is_empty() {
            self.obj.insert(
                "extra_pools".into(),
                Value::Array(pools.iter().map(ExtraPoolSpec::to_json).collect()),
            );
        }
        self
    }

    pub fn supports_custom_endpoints(mut self, yes: bool) -> Self {
        if yes {
            self.obj
                .insert("supports_custom_endpoints".into(), json!(true));
        }
        self
    }

    pub fn aggregator(mut self, yes: bool) -> Self {
        if yes {
            self.obj.insert("kind".into(), json!("aggregator"));
        }
        self
    }

    pub fn quota_exhausted_markers(mut self, markers: &[&str]) -> Self {
        if !markers.is_empty() {
            self.obj
                .insert("quota_exhausted_markers".into(), json!(markers));
        }
        self
    }

    pub fn extra(mut self, key: impl Into<String>, value: Value) -> Self {
        self.obj.insert(key.into(), value);
        self
    }

    pub fn into_value(self) -> Value {
        Value::Object(self.obj)
    }
}

/// 统一导出 `provider-plugin` 全部 WIT 入口与原生空桩，消除各供应商 crate 的重复导出样板。
#[macro_export]
macro_rules! export_provider_plugin {
    // 1. 纯 API Key，不支持 quota
    (
        list_providers: $list:path,
        models: $models:path,
        call: $call:path,
        ui_describe: $ui_describe:path,
        ui_invoke_action: $ui_invoke_action:path,
        api_key_only_msg: $auth_msg:expr,
        quota_unsupported_msg: $quota_msg:expr $(,)?
    ) => {
        $crate::__export_provider_abi_core!(
            list_providers: $list,
            models: $models,
            call: $call,
            ui_describe: $ui_describe,
            ui_invoke_action: $ui_invoke_action,
        );
        zenpie_plugin::export!("provider", "authorize", __zp_api_key_only);
        zenpie_plugin::export!("provider", "finish", __zp_api_key_only);
        zenpie_plugin::export!("provider", "refresh", __zp_api_key_only);
        zenpie_plugin::export!("provider", "quota", __zp_quota_unsupported);

        fn __zp_api_key_only(
            _: zenpie_plugin::serde_json::Value,
        ) -> Option<zenpie_plugin::serde_json::Value> {
            zenpie_plugin::result(Err(zenpie_plugin::PluginError::unsupported($auth_msg)))
        }

        fn __zp_quota_unsupported(
            _: zenpie_plugin::serde_json::Value,
        ) -> Option<zenpie_plugin::serde_json::Value> {
            zenpie_plugin::result(Err(zenpie_plugin::PluginError::unsupported($quota_msg)))
        }
    };
    // 2. 纯 API Key，支持 quota
    (
        list_providers: $list:path,
        models: $models:path,
        call: $call:path,
        quota: $quota:path,
        ui_describe: $ui_describe:path,
        ui_invoke_action: $ui_invoke_action:path,
        api_key_only_msg: $auth_msg:expr $(,)?
    ) => {
        $crate::__export_provider_abi_core!(
            list_providers: $list,
            models: $models,
            call: $call,
            ui_describe: $ui_describe,
            ui_invoke_action: $ui_invoke_action,
        );
        zenpie_plugin::export!("provider", "authorize", __zp_api_key_only);
        zenpie_plugin::export!("provider", "finish", __zp_api_key_only);
        zenpie_plugin::export!("provider", "refresh", __zp_api_key_only);
        zenpie_plugin::export!("provider", "quota", __zp_quota);

        fn __zp_api_key_only(
            _: zenpie_plugin::serde_json::Value,
        ) -> Option<zenpie_plugin::serde_json::Value> {
            zenpie_plugin::result(Err(zenpie_plugin::PluginError::unsupported($auth_msg)))
        }

        #[cfg(target_arch = "wasm32")]
        fn __zp_quota(
            args: zenpie_plugin::serde_json::Value,
        ) -> Option<zenpie_plugin::serde_json::Value> {
            $quota(args)
        }
        #[cfg(not(target_arch = "wasm32"))]
        fn __zp_quota(
            _: zenpie_plugin::serde_json::Value,
        ) -> Option<zenpie_plugin::serde_json::Value> {
            None
        }
    };
    // 3. 完整 OAuth（authorize + finish + refresh）+ quota
    (
        list_providers: $list:path,
        authorize: $authorize:path,
        finish: $finish:path,
        refresh: $refresh:path,
        models: $models:path,
        call: $call:path,
        quota: $quota:path,
        ui_describe: $ui_describe:path,
        ui_invoke_action: $ui_invoke_action:path $(,)?
    ) => {
        $crate::__export_provider_abi_core!(
            list_providers: $list,
            models: $models,
            call: $call,
            ui_describe: $ui_describe,
            ui_invoke_action: $ui_invoke_action,
        );
        zenpie_plugin::export!("provider", "authorize", __zp_authorize);
        zenpie_plugin::export!("provider", "finish", __zp_finish);
        zenpie_plugin::export!("provider", "refresh", __zp_refresh);
        zenpie_plugin::export!("provider", "quota", __zp_quota);

        #[cfg(target_arch = "wasm32")]
        fn __zp_authorize(
            args: zenpie_plugin::serde_json::Value,
        ) -> Option<zenpie_plugin::serde_json::Value> {
            $authorize(args)
        }
        #[cfg(not(target_arch = "wasm32"))]
        fn __zp_authorize(
            _: zenpie_plugin::serde_json::Value,
        ) -> Option<zenpie_plugin::serde_json::Value> {
            None
        }

        #[cfg(target_arch = "wasm32")]
        fn __zp_finish(
            args: zenpie_plugin::serde_json::Value,
        ) -> Option<zenpie_plugin::serde_json::Value> {
            $finish(args)
        }
        #[cfg(not(target_arch = "wasm32"))]
        fn __zp_finish(
            _: zenpie_plugin::serde_json::Value,
        ) -> Option<zenpie_plugin::serde_json::Value> {
            None
        }

        #[cfg(target_arch = "wasm32")]
        fn __zp_refresh(
            args: zenpie_plugin::serde_json::Value,
        ) -> Option<zenpie_plugin::serde_json::Value> {
            $refresh(args)
        }
        #[cfg(not(target_arch = "wasm32"))]
        fn __zp_refresh(
            _: zenpie_plugin::serde_json::Value,
        ) -> Option<zenpie_plugin::serde_json::Value> {
            None
        }

        #[cfg(target_arch = "wasm32")]
        fn __zp_quota(
            args: zenpie_plugin::serde_json::Value,
        ) -> Option<zenpie_plugin::serde_json::Value> {
            $quota(args)
        }
        #[cfg(not(target_arch = "wasm32"))]
        fn __zp_quota(
            _: zenpie_plugin::serde_json::Value,
        ) -> Option<zenpie_plugin::serde_json::Value> {
            None
        }
    };
    // 4. 设备码 OAuth（authorize + finish），不支持 refresh / quota（如 Copilot）
    (
        list_providers: $list:path,
        authorize: $authorize:path,
        finish: $finish:path,
        models: $models:path,
        call: $call:path,
        ui_describe: $ui_describe:path,
        ui_invoke_action: $ui_invoke_action:path,
        unsupported_msg: $unsup_msg:expr $(,)?
    ) => {
        $crate::__export_provider_abi_core!(
            list_providers: $list,
            models: $models,
            call: $call,
            ui_describe: $ui_describe,
            ui_invoke_action: $ui_invoke_action,
        );
        zenpie_plugin::export!("provider", "authorize", __zp_authorize);
        zenpie_plugin::export!("provider", "finish", __zp_finish);
        zenpie_plugin::export!("provider", "refresh", __zp_unsupported);
        zenpie_plugin::export!("provider", "quota", __zp_unsupported);

        fn __zp_unsupported(
            _: zenpie_plugin::serde_json::Value,
        ) -> Option<zenpie_plugin::serde_json::Value> {
            zenpie_plugin::result(Err(zenpie_plugin::PluginError::unsupported($unsup_msg)))
        }

        #[cfg(target_arch = "wasm32")]
        fn __zp_authorize(
            args: zenpie_plugin::serde_json::Value,
        ) -> Option<zenpie_plugin::serde_json::Value> {
            $authorize(args)
        }
        #[cfg(not(target_arch = "wasm32"))]
        fn __zp_authorize(
            _: zenpie_plugin::serde_json::Value,
        ) -> Option<zenpie_plugin::serde_json::Value> {
            None
        }

        #[cfg(target_arch = "wasm32")]
        fn __zp_finish(
            args: zenpie_plugin::serde_json::Value,
        ) -> Option<zenpie_plugin::serde_json::Value> {
            $finish(args)
        }
        #[cfg(not(target_arch = "wasm32"))]
        fn __zp_finish(
            _: zenpie_plugin::serde_json::Value,
        ) -> Option<zenpie_plugin::serde_json::Value> {
            None
        }
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __export_provider_abi_core {
    (
        list_providers: $list:path,
        models: $models:path,
        call: $call:path,
        ui_describe: $ui_describe:path,
        ui_invoke_action: $ui_invoke_action:path $(,)?
    ) => {
        zenpie_plugin::abi_section!("provider-plugin");
        zenpie_plugin::export!("provider", "list-providers", __zp_list_providers);
        zenpie_plugin::export!("provider", "models", __zp_models);
        zenpie_plugin::export!("provider", "call", __zp_call);
        zenpie_plugin::export!("ui-decl", "describe", __zp_ui_describe);
        zenpie_plugin::export!("ui-decl", "render-view", __zp_ui_describe);
        zenpie_plugin::export!("ui-decl", "invoke-action", __zp_ui_invoke_action);

        fn __zp_list_providers(
            args: zenpie_plugin::serde_json::Value,
        ) -> Option<zenpie_plugin::serde_json::Value> {
            $list(args)
        }

        #[cfg(target_arch = "wasm32")]
        fn __zp_models(
            args: zenpie_plugin::serde_json::Value,
        ) -> Option<zenpie_plugin::serde_json::Value> {
            $models(args)
        }
        #[cfg(not(target_arch = "wasm32"))]
        fn __zp_models(
            _: zenpie_plugin::serde_json::Value,
        ) -> Option<zenpie_plugin::serde_json::Value> {
            None
        }

        #[cfg(target_arch = "wasm32")]
        fn __zp_call(
            args: zenpie_plugin::serde_json::Value,
        ) -> Option<zenpie_plugin::serde_json::Value> {
            $call(args)
        }
        #[cfg(not(target_arch = "wasm32"))]
        fn __zp_call(
            _: zenpie_plugin::serde_json::Value,
        ) -> Option<zenpie_plugin::serde_json::Value> {
            None
        }

        #[cfg(target_arch = "wasm32")]
        fn __zp_ui_describe(
            args: zenpie_plugin::serde_json::Value,
        ) -> Option<zenpie_plugin::serde_json::Value> {
            $ui_describe(args)
        }
        #[cfg(not(target_arch = "wasm32"))]
        fn __zp_ui_describe(
            _: zenpie_plugin::serde_json::Value,
        ) -> Option<zenpie_plugin::serde_json::Value> {
            None
        }

        #[cfg(target_arch = "wasm32")]
        fn __zp_ui_invoke_action(
            args: zenpie_plugin::serde_json::Value,
        ) -> Option<zenpie_plugin::serde_json::Value> {
            $ui_invoke_action(args)
        }
        #[cfg(not(target_arch = "wasm32"))]
        fn __zp_ui_invoke_action(
            _: zenpie_plugin::serde_json::Value,
        ) -> Option<zenpie_plugin::serde_json::Value> {
            None
        }
    };
}

/// 分类可选 KeyPool 领取结果：仅未配置池（`invalid-input` / `not-found` / `unconfigured`）
/// 或空白凭据回退为 `Ok(None)`；`quota-exhausted`、`needs-reauth` 等错误原样透传。
pub fn classify_optional_key_result(
    res: Result<(String, String), PluginError>,
) -> Result<Option<(String, String)>, PluginError> {
    match res {
        Ok((key_id, secret)) => {
            let trimmed = secret.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                Ok(Some((key_id, trimmed.to_string())))
            }
        }
        Err(e)
            if matches!(
                e.code.as_str(),
                "invalid-input" | "not-found" | "unconfigured"
            ) =>
        {
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod optional_key_tests {
    use super::*;

    #[test]
    fn optional_key_treats_unconfigured_as_none_and_propagates_quota_exhausted() {
        assert_eq!(
            classify_optional_key_result(Ok(("1".into(), "  sk-test  ".into()))).unwrap(),
            Some(("1".into(), "sk-test".into()))
        );
        assert_eq!(
            classify_optional_key_result(Ok(("1".into(), "   ".into()))).unwrap(),
            None
        );
        for unconfigured in ["invalid-input", "not-found", "unconfigured"] {
            assert_eq!(
                classify_optional_key_result(Err(PluginError::new(unconfigured, "no pool")))
                    .unwrap(),
                None
            );
        }
        for fatal in ["quota-exhausted", "needs-reauth", "capability-denied"] {
            let err = classify_optional_key_result(Err(PluginError::new(fatal, "pool failed")))
                .expect_err("must propagate non-unconfigured keypool errors");
            assert_eq!(err.code, fatal);
        }
    }
}

#[cfg(test)]
mod gateway_path_tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn gateway_path_safety_rejects_traversal_and_accepts_native_gemini() {
        for bad in [
            "",
            "v1/chat/completions",
            "/v1//chat",
            "/a/../b",
            "/a/./b",
            "/a%2f..b",
            "/x#f",
            "/x y",
        ] {
            assert!(!is_safe_gateway_path(bad), "{bad}");
        }
        assert!(is_safe_gateway_path("/v1/chat/completions?x=1"));
        assert!(is_valid_gemini_gateway_path(
            "/v1beta/models/gemini-2.5-pro:generateContent"
        ));
        assert!(!is_valid_gemini_gateway_path("/v1beta/models/"));
        assert!(!is_valid_gemini_gateway_path("/v1/chat/completions"));
    }

    #[test]
    fn auth_header_variants_route_gemini_anthropic_and_bearer() {
        let client = json!([]);
        let gemini =
            gemini_or_path_auth_headers(&client, "k", "/v1beta/models/g:generateContent", "v");
        let gemini = Value::Array(gemini);
        assert_eq!(
            header_value(&gemini, "x-goog-api-key").as_deref(),
            Some("k")
        );
        assert!(header_value(&gemini, "authorization").is_none());

        let anthropic = Value::Array(gemini_or_path_auth_headers(
            &client,
            "k",
            "/v1/messages",
            "v",
        ));
        assert_eq!(header_value(&anthropic, "x-api-key").as_deref(), Some("k"));
        assert!(header_value(&anthropic, "authorization").is_none());

        let dual = Value::Array(bearer_plus_anthropic_auth_headers(
            &client,
            "k",
            "/v1/messages",
            "v",
        ));
        assert_eq!(
            header_value(&dual, "authorization").as_deref(),
            Some("Bearer k")
        );
        assert_eq!(header_value(&dual, "x-api-key").as_deref(), Some("k"));

        let bearer = Value::Array(bearer_plus_anthropic_auth_headers(
            &client,
            "k",
            "/v1/chat/completions",
            "v",
        ));
        assert_eq!(
            header_value(&bearer, "authorization").as_deref(),
            Some("Bearer k")
        );
        assert!(header_value(&bearer, "x-api-key").is_none());
    }
}
