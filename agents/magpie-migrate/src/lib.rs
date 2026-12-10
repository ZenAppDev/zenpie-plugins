//! `agent-magpie-migrate`：把 magpie 的供应商与远程 MCP 服务导入 ZenPie（`agent` 多例槽位）。
//!
//! ## 做什么
//!
//! 读取 magpie 的 `~/.config/magpie/providers.json` 与 `library.json`（设了 `$XDG_CONFIG_HOME`
//! 时也在那里的 `magpie/` 下找），把能在 ZenPie 落地的部分合并进 ZenPie 自己的
//! `~/.zenpie/data/gateway.json`：
//!
//! | magpie | ZenPie（`gateway.json`） |
//! | --- | --- |
//! | `providers.json` 里带上游地址、未停用的供应商 | `plugin_settings["provider-std"]["default"]["instances"]`，每个上游端点一个实例 |
//! | 这些实例的自定义主机 | `granted_hosts["provider-std"]` |
//! | `library.json` 里分给 Agent 的远程（Streamable HTTP）MCP 服务 | `mcp.servers` 与 `mcp.assignments` |
//! | 这些服务的主机 | `granted_hosts["mcp-hub"]` |
//!
//! ## 不做什么
//!
//! - **不迁移任何密钥**（供应商 API Key、多 Key、MCP 鉴权头、OAuth 应用）。`gateway.json` 的 KeyPool
//!   加载时强制解密 `enc:v1:` 密文，插件又拿不到主密钥，明文写进去会让 `zenpied` 起不来。
//! - 不迁移 stdio / SSE 的 MCP 服务、magpie 自带或由远程 magpie 转发的服务，以及没有分给
//!   ZenPie 有适配器的 Agent 的服务。
//! - 不迁移模型勾选、路由组、联网搜索 API、订阅登录（ChatGPT、Claude 等 OAuth 账号）、Profiles 与应用偏好。
//! - 不改 `active_plugins`：`provider-std` 是否启用由用户在插件中心决定。
//!
//! ## 怎么运行
//!
//! 插件只产出 `SyncPlan`，自己不写盘：在桌面端「Agent 接入」里对本插件「预览 Diff」，用户在原生
//! 确认框里核对 `gateway.json` 的逐行变化，确认后由 `zenpie-agent` 落盘（先留快照，可一键回滚）。
//! 写入一律是追加：已有的实例、服务与分配记录保持原样，不会被导入覆盖；重复导入不会再产生变化。
//!
//! 运行中的 `zenpied` 只在启动时读取 `gateway.json`，所以**导入后要重启 ZenPie**；重启之前 `zenpied`
//! 每次保存配置，都会用内存里的旧配置盖掉这次导入。

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};
use zenpie_plugin::{PluginError, result};

/// 与 `plugin.toml` 的 `id` 一致，也是 `SyncPlan.agent`（宿主校验两者相等）。
pub const PLUGIN_ID: &str = "agent-magpie-migrate";
/// 在桌面端「Agent 接入」里显示为一个同名的条目。
pub const AGENT_ID: &str = "magpie-migrate";
/// 唯一会写入的文件：ZenPie 网关配置。
pub const GATEWAY_JSON: &str = "~/.zenpie/data/gateway.json";
/// 承载标准协议供应商的官方插件。
const PROVIDER_STD: &str = "provider-std";
/// 内置 MCP 中枢在 KeyPool 与主机授权里沿用的命名空间。
const MCP_HUB: &str = "mcp-hub";
/// magpie 与官方 `agent-*` 适配器共用的 Agent id；其余 magpie Agent 在 ZenPie 里没有适配器。
const KNOWN_AGENTS: &[&str] = &["claude", "codex", "dsh", "opencode", "pi", "zed"];
/// `provider-std` 在 `instances` 未配置时内置的三个供应商：`(id, kind, base_url)`。
const BUILTIN_INSTANCES: &[(&str, &str, &str)] = &[
    ("openai", "openai", "https://api.openai.com"),
    ("anthropic", "anthropic", "https://api.anthropic.com"),
    (
        "gemini",
        "gemini",
        "https://generativelanguage.googleapis.com/v1beta/openai",
    ),
];
/// 内置 MCP 中枢留给自带工具的条目 id，导入的服务不能与之重名。
const RESERVED_MCP_IDS: &[&str] = &["web_search", "fetch"];
/// `provider-std` 白名单里已有的三个主机：导入指向它们的实例不用再授权。
const BUILTIN_HOSTS: &[&str] = &[
    "api.openai.com",
    "api.anthropic.com",
    "generativelanguage.googleapis.com",
];

// ---------------------------------------------------------------------------
// 地址
// ---------------------------------------------------------------------------

/// 取地址的主机名：小写，去掉端口与 IPv6 的方括号。
pub fn url_host(url: &str) -> Option<String> {
    let (_, rest) = url.trim().split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let host_port = authority.rsplit('@').next()?;
    let host = match host_port.strip_prefix('[') {
        Some(inner) => inner.split(']').next()?,
        None => match host_port.rsplit_once(':') {
            Some((host, port)) if port.bytes().all(|b| b.is_ascii_digit()) => host,
            _ => host_port,
        },
    };
    (!host.is_empty()).then(|| host.trim_end_matches('.').to_ascii_lowercase())
}

/// 把主机名读成 IPv4 点分四段。
fn dotted_quad(host: &str) -> Option<[u8; 4]> {
    let mut out = [0u8; 4];
    let mut parts = host.split('.');
    for slot in &mut out {
        let part = parts.next()?;
        if part.is_empty() || part.len() > 3 || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        *slot = part.parse().ok()?;
    }
    parts.next().is_none().then_some(out)
}

/// 本机回环地址：`provider-std` 与内置 MCP 中枢都连不上。
fn is_loopback(host: &str) -> bool {
    host == "localhost"
        || host.ends_with(".localhost")
        || matches!(dotted_quad(host), Some([127, ..]) | Some([0, 0, 0, 0]))
        || host == "::1"
}

/// 本机、内网与链路本地地址：内置 MCP 中枢只连公网。
fn is_private_network(host: &str) -> bool {
    if is_loopback(host) || host.starts_with("fe80:") {
        return true;
    }
    if matches!(
        host.split(':').next().and_then(|h| h.get(..2)),
        Some("fc" | "fd")
    ) {
        return true; // fc00::/7
    }
    match dotted_quad(host) {
        Some([10, ..]) | Some([192, 168, ..]) | Some([169, 254, ..]) => true,
        Some([172, second, ..]) => (16..=31).contains(&second),
        Some([100, second, ..]) => (64..=127).contains(&second),
        _ => false,
    }
}

/// 去掉结尾的 ASCII 后缀（不分大小写）；按字节比较，免得切在多字节字符中间。
fn strip_suffix_ci<'a>(text: &'a str, suffix: &str) -> Option<&'a str> {
    let at = text.len().checked_sub(suffix.len())?;
    text.as_bytes()[at..]
        .eq_ignore_ascii_case(suffix.as_bytes())
        .then(|| &text[..at])
}

fn same_url(a: &str, b: &str) -> bool {
    a.trim().trim_end_matches('/') == b.trim().trim_end_matches('/')
}

/// 上游地址在 magpie `providers.json` 里的字段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Endpoint {
    /// OpenAI Chat Completions 兼容地址。
    Chat,
    /// OpenAI Responses 兼容地址。
    Responses,
    /// Anthropic Messages 兼容地址。
    Anthropic,
    /// Google Gemini 原生地址。
    Gemini,
}

impl Endpoint {
    /// 一个供应商有多个端点时，后面几个实例的 id 后缀。
    fn id_suffix(self) -> &'static str {
        match self {
            Self::Chat => "",
            Self::Responses => "-responses",
            Self::Anthropic => "-anthropic",
            Self::Gemini => "-gemini",
        }
    }
}

/// 把 magpie 保存的上游地址换成 `provider-std` 实例的 `(kind, base_url)`；地址为空时返回 `None`。
///
/// `provider-std` 在 `base_url` 后面拼网关路径（`/v1/chat/completions`、`/v1/messages`、
/// `/v1beta/models/…`），而 magpie 按各家文档的写法保存地址，所以要先把版本段去掉：
/// - OpenAI 兼容地址以 `/v1` 结尾（OpenAI、DeepSeek…），去掉；
/// - Anthropic 兼容地址是根路径，或以 `/v1`、`/v1/messages` 结尾，去到根（DeepSeek 的 `…/anthropic` 保留）；
/// - Gemini 原生地址以 `/v1beta` 结尾，补成 `provider-std` 内置的 `…/v1beta/openai`：原生与
///   OpenAI 兼容两种请求都从这一个实例出去，AI Studio 的 OpenAI 兼容地址本身就是这个形式。
pub fn std_endpoint(field: Endpoint, raw: &str) -> Option<(&'static str, String)> {
    let base = raw.trim().trim_end_matches('/');
    if base.is_empty() {
        return None;
    }
    Some(match field {
        Endpoint::Chat | Endpoint::Responses => {
            if base.ends_with("/v1beta/openai") {
                ("gemini", base.to_string())
            } else {
                (
                    "openai",
                    strip_suffix_ci(base, "/v1").unwrap_or(base).to_string(),
                )
            }
        }
        Endpoint::Anthropic => {
            let root = strip_suffix_ci(base, "/v1/messages")
                .or_else(|| strip_suffix_ci(base, "/v1"))
                .unwrap_or(base);
            ("anthropic", root.to_string())
        }
        Endpoint::Gemini => {
            let root = strip_suffix_ci(base, "/v1beta/openai")
                .or_else(|| strip_suffix_ci(base, "/v1beta"))
                .or_else(|| strip_suffix_ci(base, "/v1"))
                .unwrap_or(base);
            ("gemini", format!("{root}/v1beta/openai"))
        }
    })
}

// ---------------------------------------------------------------------------
// magpie → 待导入条目
// ---------------------------------------------------------------------------

/// 一个待导入的 `provider-std` 实例。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Instance {
    /// 实例 id，也是它缺省的 KeyPool 名。
    pub id: String,
    /// `openai` / `anthropic` / `gemini`。
    pub kind: &'static str,
    /// 基础地址，不含版本段。
    pub base_url: String,
}

/// 一个待导入的远程 MCP 服务。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpImport {
    /// 条目 id（小写 slug）。
    pub id: String,
    /// 展示名，沿用 magpie 里的服务名。
    pub label: String,
    /// Streamable HTTP 端点。
    pub url: String,
    /// 在 magpie 里分到这个服务、且 ZenPie 有适配器的 Agent。
    pub agents: Vec<String>,
    /// magpie 里带鉴权头或 OAuth 应用：导入后需要用户重新填写。
    pub needs_auth: bool,
}

/// MCP 服务没有被导入的原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum McpSkip {
    /// stdio 本地命令或 SSE：ZenPie 只支持 Streamable HTTP。
    Unsupported,
    /// magpie 自带的工具服务，或由远程 magpie 转发的服务。
    MagpieOwned,
    /// 已停用，或没分给任何 ZenPie 有适配器的 Agent。
    Unassigned,
    /// 不是公网 HTTPS 地址，或带未替换的占位符。
    UnusableUrl,
    /// 服务名转不出合法的条目 id。
    Unnamed,
}

impl McpSkip {
    fn reason(self) -> &'static str {
        match self {
            Self::Unsupported => "是 stdio 或 SSE 服务，ZenPie 只支持 Streamable HTTP",
            Self::MagpieOwned => "是 magpie 自带的工具或由远程 magpie 转发",
            Self::Unassigned => "已停用，或没有分给 ZenPie 有适配器的 Agent",
            Self::UnusableUrl => "不是公网 HTTPS 地址",
            Self::Unnamed => "名字转不出合法的条目 id",
        }
    }
}

/// 导入时跳过了什么、还需要用户做什么；由 Wasm 端写进宿主日志。
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// `(级别, 说明)`，级别同 `host::log`：`2` 是 info，`3` 是 warn。
    pub notes: Vec<(u8, String)>,
}

impl Report {
    fn note(&mut self, level: u8, text: impl Into<String>) {
        self.notes.push((level, text.into()));
    }

    fn skipped(&mut self, what: &str, why: &str, names: &[String]) {
        if !names.is_empty() {
            self.note(
                3,
                format!(
                    "{} 个{what}未导入（{why}）：{}",
                    names.len(),
                    names.join("、")
                ),
            );
        }
    }
}

fn field<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn parse_magpie(text: &str, file: &str) -> Result<Value, PluginError> {
    serde_json::from_str(text.trim_start_matches('\u{feff}'))
        .map_err(|_| PluginError::invalid_input(format!("magpie 的 {file} 不是合法 JSON")))
}

/// 解析 magpie 的 `providers.json`：顶层是对象，供应商在 `providers` 下。
pub fn parse_providers(text: &str) -> Result<Value, PluginError> {
    parse_magpie(text, "providers.json")
}

/// 解析 magpie 的 `library.json`。
pub fn parse_library(text: &str) -> Result<Value, PluginError> {
    parse_magpie(text, "library.json")
}

/// 把 magpie 的一个供应商映射成 `provider-std` 实例；没有上游地址（订阅登录只留了模型勾选）时返回空。
///
/// 有几个不同的上游端点就生成几个实例：第一个沿用 magpie 的 id，其余在后面加端点名
/// （`deepseek-anthropic`）。ZenPie 的一个实例只对应一种协议，而 magpie 的预设大多同时给出
/// OpenAI 兼容与 Anthropic 兼容两个地址。
pub fn provider_instances(provider: &Value) -> Vec<Instance> {
    let id = field(provider, "id").trim();
    if id.is_empty() {
        return Vec::new();
    }
    let mut out: Vec<Instance> = Vec::new();
    for (endpoint, raw) in [
        (Endpoint::Chat, field(provider, "chat")),
        (Endpoint::Responses, field(provider, "responses")),
        (Endpoint::Anthropic, field(provider, "anthropic")),
        (Endpoint::Gemini, field(provider, "gemini")),
    ] {
        let Some((kind, base_url)) = std_endpoint(endpoint, raw) else {
            continue;
        };
        if out.iter().any(|i| i.kind == kind && i.base_url == base_url) {
            continue;
        }
        let instance_id = if out.is_empty() {
            id.to_string()
        } else {
            format!("{id}{}", endpoint.id_suffix())
        };
        out.push(Instance {
            id: instance_id,
            kind,
            base_url,
        });
    }
    out
}

fn provider_label(provider: &Value) -> String {
    let name = field(provider, "name").trim();
    if name.is_empty() {
        field(provider, "id").trim().to_string()
    } else {
        name.to_string()
    }
}

/// 读取 `providers.json` 里能导入的供应商。
pub fn map_providers(providers: &Value, report: &mut Report) -> Vec<Instance> {
    let mut out = Vec::new();
    let mut no_address = 0usize;
    let mut disabled = Vec::new();
    let mut loopback = Vec::new();
    let mut keyed = Vec::new();
    for provider in providers
        .get("providers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let instances = provider_instances(provider);
        if instances.is_empty() {
            no_address += 1;
            continue;
        }
        if provider.get("off").and_then(Value::as_bool) == Some(true) {
            disabled.push(provider_label(provider));
            continue;
        }
        let (importable, unusable): (Vec<Instance>, Vec<Instance>) = instances
            .into_iter()
            .partition(|i| url_host(&i.base_url).is_some_and(|h| !is_loopback(&h)));
        if !importable.is_empty()
            && (!field(provider, "key").trim().is_empty()
                || provider
                    .get("keys")
                    .and_then(Value::as_array)
                    .is_some_and(|keys| !keys.is_empty()))
        {
            keyed.push(provider_label(provider));
        }
        loopback.extend(unusable.into_iter().map(|i| i.id));
        out.extend(importable);
    }
    if no_address > 0 {
        report.note(
            2,
            format!("{no_address} 个条目没有上游地址（订阅登录留下的模型勾选），不需要导入"),
        );
    }
    report.skipped("供应商", "在 magpie 里已停用", &disabled);
    report.skipped(
        "供应商端点",
        "指向本机回环地址或没有主机名，provider-std 连不上",
        &loopback,
    );
    if !keyed.is_empty() {
        report.note(
            3,
            format!(
                "供应商 {} 的 API Key 没有迁移：导入后请在「模型与路由」里重新填写",
                keyed.join("、")
            ),
        );
    }
    out
}

/// 服务名转成内置 MCP 中枢的条目 id：小写字母、数字与 `-` `_` `.`，最长 64。
fn mcp_id(name: &str) -> String {
    name.trim()
        .chars()
        .filter_map(|c| match c.to_ascii_lowercase() {
            'a'..='z' | '0'..='9' | '-' | '_' | '.' => Some(c.to_ascii_lowercase()),
            ' ' => Some('-'),
            _ => None,
        })
        .take(64)
        .collect()
}

/// 内置 MCP 中枢只连公网 HTTPS；带占位符或 `#` 片段的地址宿主也不收。
fn mcp_url_is_importable(url: &str) -> bool {
    url.len() <= 2048
        && !url.contains(['{', '}', '#'])
        && url
            .split_once("://")
            .is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case("https"))
        && url_host(url).is_some_and(|h| !is_private_network(&h))
}

/// 把 magpie `library.json` 里的一个 MCP 服务转成待导入条目。
pub fn mcp_import(server: &Value) -> Result<McpImport, McpSkip> {
    if !field(server, "plugin").trim().is_empty() || !field(server, "bridge").trim().is_empty() {
        return Err(McpSkip::MagpieOwned);
    }
    if field(server, "transport") != "http" {
        return Err(McpSkip::Unsupported);
    }
    let url = field(server, "url").trim().to_string();
    if !mcp_url_is_importable(&url) {
        return Err(McpSkip::UnusableUrl);
    }
    let agents: Vec<String> = KNOWN_AGENTS
        .iter()
        .filter(|agent| {
            server
                .get("agents")
                .and_then(Value::as_array)
                .is_some_and(|list| list.iter().any(|a| a.as_str() == Some(**agent)))
        })
        .map(|agent| agent.to_string())
        .collect();
    if agents.is_empty() || server.get("hidden").and_then(Value::as_bool) == Some(true) {
        return Err(McpSkip::Unassigned);
    }
    let id = mcp_id(field(server, "name"));
    if id.is_empty() || id == "." || id == ".." {
        return Err(McpSkip::Unnamed);
    }
    Ok(McpImport {
        id,
        label: field(server, "name")
            .trim()
            .chars()
            .filter(|c| !c.is_control())
            .take(120)
            .collect(),
        url,
        agents,
        needs_auth: server
            .get("headers")
            .and_then(Value::as_object)
            .is_some_and(|h| !h.is_empty())
            || server
                .get("accounts")
                .and_then(Value::as_array)
                .is_some_and(|a| !a.is_empty())
            || server.get("oauth").is_some_and(|o| !o.is_null()),
    })
}

/// 读取 `library.json` 里能导入的远程 MCP 服务。
pub fn map_mcp(library: &Value, report: &mut Report) -> Vec<McpImport> {
    let mut out = Vec::new();
    let mut skipped: BTreeMap<McpSkip, Vec<String>> = BTreeMap::new();
    for server in library
        .get("mcp")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let name = field(server, "name").trim().to_string();
        match mcp_import(server) {
            Ok(import) => out.push(import),
            Err(why) => skipped.entry(why).or_default().push(name),
        }
    }
    for (why, names) in skipped {
        report.skipped("MCP 服务", why.reason(), &names);
    }
    let authed: Vec<String> = out
        .iter()
        .filter(|m| m.needs_auth)
        .map(|m| m.label.clone())
        .collect();
    if !authed.is_empty() {
        report.note(
            3,
            format!(
                "MCP 服务 {} 的鉴权头或 OAuth 登录没有迁移：导入后请在 MCP 页面重新填写",
                authed.join("、")
            ),
        );
    }
    out
}

// ---------------------------------------------------------------------------
// gateway.json 的合并
// ---------------------------------------------------------------------------

fn builtin_instances() -> Map<String, Value> {
    BUILTIN_INSTANCES
        .iter()
        .map(|(id, kind, base_url)| {
            (
                (*id).to_string(),
                json!({"kind": kind, "base_url": base_url}),
            )
        })
        .collect()
}

/// 与 `provider-std` 读取实例的规则一致：缺 `kind` 当 `openai`，缺 `base_url` 用该 kind 的内置地址。
fn instance_endpoint(instance: &Value) -> Option<(&'static str, String)> {
    let kind = match field(instance, "kind") {
        "" | "openai" => "openai",
        "anthropic" => "anthropic",
        "gemini" => "gemini",
        _ => return None,
    };
    let base_url = match field(instance, "base_url").trim() {
        "" => BUILTIN_INSTANCES
            .iter()
            .find(|(_, k, _)| *k == kind)?
            .2
            .to_string(),
        configured => configured.to_string(),
    };
    Some((kind, base_url))
}

fn entry_id(entry: &Value) -> Option<String> {
    let id = field(entry, "id").trim();
    (!id.is_empty()).then(|| id.to_ascii_lowercase())
}

/// `base` 没被占用就用它，否则依次试 `base-2`、`base-3`…
fn free_id(taken: impl Fn(&str) -> bool, base: &str) -> String {
    if !taken(base) {
        return base.to_string();
    }
    (2..)
        .map(|n| format!("{base}-{n}"))
        .find(|id| !taken(id))
        .unwrap_or_else(|| base.to_string())
}

/// 一次键设置：`{"keys": […], "value": …}`，即 `SyncPlan` 的 `KeyEdit` 线上形态。
fn set(keys: &[&str], value: Value) -> Value {
    json!({"keys": keys, "value": value})
}

fn merge_hosts(current: Option<&Value>, additions: &BTreeSet<String>) -> Option<Value> {
    let mut list: Vec<Value> = current
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut changed = false;
    for host in additions {
        if !list
            .iter()
            .any(|h| h.as_str().is_some_and(|h| h.eq_ignore_ascii_case(host)))
        {
            list.push(Value::String(host.clone()));
            changed = true;
        }
    }
    changed.then_some(Value::Array(list))
}

#[cfg(test)]
fn touched_keys(edit: &Value) -> String {
    edit["keys"]
        .as_array()
        .expect("keys")
        .iter()
        .map(|k| k.as_str().expect("str"))
        .collect::<Vec<_>>()
        .join(".")
}

/// 算出一次导入要对 `gateway.json` 做的键设置；`gateway` 是文件当前的内容。
///
/// 只追加，不覆盖：
/// - 已有实例指向同一端点时不再导入（`instances` 还没配置时，内置的三个供应商也算在内；
///   否则 `provider-std` 一旦看到非空的 `instances` 就不再提供它们，所以追加时先把它们写明）；
/// - id 被别的端点占着就改用 `-2`、`-3`；
/// - MCP 服务按地址去重（与宿主新增服务的规则一致），已有的服务与分配记录原样保留。
pub fn plan_import(
    gateway: &Value,
    instances: &[Instance],
    mcps: &[McpImport],
    report: &mut Report,
) -> Result<Vec<Value>, PluginError> {
    if gateway.get("schema_version").and_then(Value::as_u64) != Some(1) {
        return Err(PluginError::invalid_input(format!(
            "{GATEWAY_JSON} 不存在，或不是 ZenPie 写出的配置（缺少 `schema_version: 1`）：请先启动一次 ZenPie 再导入"
        )));
    }
    let mut edits = Vec::new();

    // ---- 供应商 ----
    let current = gateway.pointer(&format!(
        "/plugin_settings/{PROVIDER_STD}/default/instances"
    ));
    let existing = match current {
        Some(Value::Object(map)) if !map.is_empty() => map.clone(),
        None | Some(Value::Null) | Some(Value::Object(_)) => builtin_instances(),
        Some(_) => {
            return Err(PluginError::invalid_input(
                "gateway.json 里 provider-std 的 instances 不是对象",
            ));
        }
    };
    let mut merged = existing.clone();
    let mut provider_hosts = BTreeSet::new();
    let mut same_endpoint = Vec::new();
    let mut added_instances = 0usize;
    for instance in instances {
        let endpoint = (instance.kind, instance.base_url.clone());
        if existing
            .iter()
            .any(|(_, v)| instance_endpoint(v).as_ref() == Some(&endpoint))
        {
            same_endpoint.push(instance.id.clone());
            continue;
        }
        let id = free_id(|id| merged.contains_key(id), &instance.id);
        merged.insert(
            id,
            json!({"kind": instance.kind, "base_url": instance.base_url}),
        );
        added_instances += 1;
        if let Some(host) = url_host(&instance.base_url)
            && !BUILTIN_HOSTS.contains(&host.as_str())
        {
            provider_hosts.insert(host);
        }
    }
    if added_instances > 0 {
        edits.push(set(
            &["plugin_settings", PROVIDER_STD, "default", "instances"],
            Value::Object(merged),
        ));
    }
    if let Some(hosts) = merge_hosts(
        gateway.pointer(&format!("/granted_hosts/{PROVIDER_STD}")),
        &provider_hosts,
    ) {
        edits.push(set(&["granted_hosts", PROVIDER_STD], hosts));
    }
    report.skipped(
        "供应商端点",
        "ZenPie 里已有指向同一端点的实例",
        &same_endpoint,
    );

    // ---- MCP ----
    let mut mcp = gateway
        .get("mcp")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut servers: Vec<Value> = mcp
        .get("servers")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut assignments: Vec<Value> = mcp
        .get("assignments")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut used: BTreeSet<String> = servers
        .iter()
        .chain(&assignments)
        .filter_map(entry_id)
        .collect();
    used.extend(RESERVED_MCP_IDS.iter().map(|id| (*id).to_string()));
    let mut mcp_hosts = BTreeSet::new();
    let mut same_server = Vec::new();
    let mut imported = 0usize;
    for server in mcps {
        if servers
            .iter()
            .any(|s| same_url(field(s, "url"), &server.url))
        {
            same_server.push(server.label.clone());
            continue;
        }
        let id = free_id(|id| used.contains(id), &server.id);
        used.insert(id.clone());
        servers.push(json!({
            "id": id,
            "label": server.label,
            "url": server.url,
            "source": {"kind": "manual"},
            "auth_headers": [],
        }));
        assignments.push(json!({
            "id": id,
            "label": server.label,
            "enabled": true,
            "targets": {"mode": "specific", "agents": server.agents},
            "load_mode": "dynamic",
        }));
        if let Some(host) = url_host(&server.url) {
            mcp_hosts.insert(host);
        }
        imported += 1;
    }
    if imported > 0 {
        mcp.insert("enabled".into(), Value::Bool(true));
        mcp.insert("servers".into(), Value::Array(servers));
        mcp.insert("assignments".into(), Value::Array(assignments));
        edits.push(set(&["mcp"], Value::Object(mcp)));
        if let Some(hosts) = merge_hosts(
            gateway.pointer(&format!("/granted_hosts/{MCP_HUB}")),
            &mcp_hosts,
        ) {
            edits.push(set(&["granted_hosts", MCP_HUB], hosts));
        }
    }
    report.skipped("MCP 服务", "ZenPie 里已有同一地址的服务", &same_server);

    if edits.is_empty() {
        report.note(2, "magpie 里没有需要导入的新内容");
    } else {
        report.note(
            2,
            format!(
                "导入 {added_instances} 个供应商端点、{imported} 个 MCP 服务；确认后请重启 ZenPie"
            ),
        );
    }
    Ok(edits)
}

/// 把键设置装进 `SyncPlan`：全部落在 `gateway.json` 上的一个 `edit_structured`。
pub fn build_plan(edits: &[Value]) -> Value {
    let mut operations = Vec::new();
    if !edits.is_empty() {
        operations.push(json!({
            "kind": "edit_structured",
            "path": GATEWAY_JSON,
            "format": "jsonc",
            "edits": edits,
        }));
    }
    json!({"agent": PLUGIN_ID, "operations": operations})
}

// ---------------------------------------------------------------------------
// 声明
// ---------------------------------------------------------------------------

/// `list-agents`：与其他官方 agent 插件同一形状。
pub fn list_agents() -> Value {
    json!([{
        "id": AGENT_ID,
        "label": "Import from magpie",
        "binary": "magpie",
        "scopes": ["global"],
        "skills": false,
    }])
}

/// 设置页（纯函数，可单测）。
pub fn describe() -> Value {
    json!({
        "layout": "form_settings",
        "nodes": [
            {"type": "section", "title": "从 magpie 导入", "children": [
                {"type": "key_value", "label": "读取", "value": "~/.config/magpie/providers.json、library.json"},
                {"type": "key_value", "label": "写入", "value": GATEWAY_JSON},
                {"type": "table", "columns": ["magpie 里的内容", "导入结果"], "rows": [
                    ["带上游地址的 API Key 供应商", "每个上游端点一个 provider-std 实例"],
                    ["分给 Agent 的远程 MCP 服务", "写进内置 MCP 中枢，保留原来的 Agent 分配"],
                    ["API Key、MCP 鉴权头、OAuth 登录", "不迁移，导入后重新填写"],
                    ["stdio / SSE 的 MCP 服务、模型勾选、路由组", "不迁移"]
                ]}
            ]},
            {"type": "section", "title": "使用步骤", "children": [
                {"type": "key_value", "label": "1", "value": "在「Agent 接入」的本条目上点「预览 Diff」，核对 gateway.json 的变化后确认"},
                {"type": "key_value", "label": "2", "value": "马上重启 ZenPie：网关只在启动时读取 gateway.json"},
                {"type": "key_value", "label": "3", "value": "在「模型与路由」与 MCP 页面给导入的条目补上密钥"}
            ]}
        ]
    })
}

zenpie_plugin::abi_section!("agent-plugin");

zenpie_plugin::export!("agent", "list-agents", list_agents_handler);
zenpie_plugin::export!("agent", "detect", detect);
zenpie_plugin::export!("agent", "plan-sync", plan_sync);
zenpie_plugin::export!("agent", "plan-unsync", plan_unsync);
zenpie_plugin::export!("ui-decl", "describe", ui_describe);
zenpie_plugin::export!("ui-decl", "render-view", ui_describe);
zenpie_plugin::export!("ui-decl", "invoke-action", invoke_action);

fn list_agents_handler(_: Value) -> Option<Value> {
    result(Ok(list_agents()))
}

/// 导入的条目与手动添加的没有区别，无法单独摘掉；撤销用宿主为每次同步留下的快照。
fn plan_unsync(_: Value) -> Option<Value> {
    result(Err(PluginError::unsupported(
        "导入的条目和手动添加的分不开，无法单独解绑；要撤销，请在本条目的同步记录里点「回滚」",
    )))
}

fn ui_describe(_: Value) -> Option<Value> {
    result(Ok(describe()))
}

fn invoke_action(_: Value) -> Option<Value> {
    result(Err(PluginError::unsupported(
        "agent-magpie-migrate 没有界面动作",
    )))
}

#[cfg(target_arch = "wasm32")]
mod wasm {
    use super::*;
    use zenpie_plugin::guest::host;

    /// 单个文件最多读这么多字节；宿主超出后静默截断，截断的 JSON 解析会失败并报错。
    const MAX_BYTES: u32 = 8 * 1024 * 1024;
    /// magpie 的配置目录，先后同 magpie 自己读取的顺序：设了 `$XDG_CONFIG_HOME` 时是它下面的
    /// `magpie/`，否则是 `~/.config/magpie`（所有平台一样）；两个都有的话以后一个为备份，不读。
    const MAGPIE_DIRS: [&str; 2] = ["$CONFIG_DIR/magpie", "~/.config/magpie"];

    fn read_magpie(name: &str) -> Result<Option<String>, PluginError> {
        for dir in MAGPIE_DIRS {
            if let Some(text) = host::read_text_file(&format!("{dir}/{name}"), MAX_BYTES)? {
                return Ok(Some(text));
            }
        }
        Ok(None)
    }

    pub fn detect(_args: Value) -> Option<Value> {
        result(detect_inner())
    }

    fn detect_inner() -> Result<Value, PluginError> {
        let binary = host::probe_binary("magpie")?;
        let mut configs = Vec::new();
        for name in ["providers.json", "library.json"] {
            for dir in MAGPIE_DIRS {
                let path = format!("{dir}/{name}");
                if host::path_exists(&path)? {
                    configs.push(path);
                    break;
                }
            }
        }
        Ok(json!({
            "agent": AGENT_ID,
            "installed": binary.is_some() || !configs.is_empty(),
            "binary": binary,
            "configs": configs,
        }))
    }

    pub fn plan_sync(args: Value) -> Option<Value> {
        result(plan_sync_inner(&args["input"]))
    }

    fn plan_sync_inner(_input: &Value) -> Result<Value, PluginError> {
        let gateway = host::read_text_file(GATEWAY_JSON, MAX_BYTES)?.ok_or_else(|| {
            PluginError::invalid_input(format!("{GATEWAY_JSON} 不存在：请先启动一次 ZenPie 再导入"))
        })?;
        let gateway: Value = serde_json::from_str(gateway.trim_start_matches('\u{feff}'))
            .map_err(|_| PluginError::invalid_input(format!("{GATEWAY_JSON} 不是合法 JSON")))?;
        let providers = match read_magpie("providers.json")? {
            Some(text) => parse_providers(&text)?,
            None => Value::Null,
        };
        let library = match read_magpie("library.json")? {
            Some(text) => parse_library(&text)?,
            None => Value::Null,
        };
        let mut report = Report::default();
        let instances = map_providers(&providers, &mut report);
        let mcps = map_mcp(&library, &mut report);
        let edits = plan_import(&gateway, &instances, &mcps, &mut report)?;
        let plan = build_plan(&edits);
        for (level, note) in &report.notes {
            host::log(*level, note);
        }
        Ok(plan)
    }
}

#[cfg(target_arch = "wasm32")]
use wasm::{detect, plan_sync};

#[cfg(not(target_arch = "wasm32"))]
fn detect(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn plan_sync(_: Value) -> Option<Value> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// magpie 各预设保存地址的写法（`internal/provider/presets.go`）。
    #[test]
    fn std_endpoint_undresses_the_way_magpie_stores_preset_urls() {
        let cases = [
            (
                Endpoint::Chat,
                "https://api.openai.com/v1",
                "openai",
                "https://api.openai.com",
            ),
            (
                Endpoint::Responses,
                "https://api.openai.com/v1/",
                "openai",
                "https://api.openai.com",
            ),
            (
                Endpoint::Chat,
                "https://api.deepseek.com/V1",
                "openai",
                "https://api.deepseek.com",
            ),
            (
                Endpoint::Chat,
                "https://api.x.ai/v1",
                "openai",
                "https://api.x.ai",
            ),
            (
                Endpoint::Anthropic,
                "https://api.anthropic.com",
                "anthropic",
                "https://api.anthropic.com",
            ),
            (
                Endpoint::Anthropic,
                "https://api.anthropic.com/v1/messages",
                "anthropic",
                "https://api.anthropic.com",
            ),
            (
                Endpoint::Anthropic,
                "https://api.deepseek.com/anthropic",
                "anthropic",
                "https://api.deepseek.com/anthropic",
            ),
            (
                Endpoint::Anthropic,
                "https://api.x.ai",
                "anthropic",
                "https://api.x.ai",
            ),
            (
                Endpoint::Chat,
                "https://generativelanguage.googleapis.com/v1beta/openai",
                "gemini",
                "https://generativelanguage.googleapis.com/v1beta/openai",
            ),
            (
                Endpoint::Gemini,
                "https://generativelanguage.googleapis.com/v1beta",
                "gemini",
                "https://generativelanguage.googleapis.com/v1beta/openai",
            ),
        ];
        for (endpoint, raw, kind, base_url) in cases {
            assert_eq!(
                std_endpoint(endpoint, raw),
                Some((kind, base_url.to_string())),
                "{raw}"
            );
        }
        assert_eq!(std_endpoint(Endpoint::Chat, "  "), None);
        assert_eq!(std_endpoint(Endpoint::Anthropic, ""), None);
        // 结尾是多字节字符时不能切坏
        assert_eq!(
            std_endpoint(Endpoint::Chat, "https://例子.测试/v1"),
            Some(("openai", "https://例子.测试".to_string()))
        );
    }

    /// 映射出的实例最终请求的上游地址，就是 magpie 请求的那个。
    #[test]
    fn migrated_instances_reach_the_same_upstream_urls_as_magpie() {
        use provider_std::Instance as Std;
        let std = |kind: &str, base_url: &str| Std {
            id: "x".into(),
            kind: kind.into(),
            base_url: base_url.into(),
        };
        // magpie：OpenAI 兼容地址 + /chat/completions、/responses
        assert_eq!(
            std("openai", "https://api.openai.com").upstream_url("/v1/chat/completions"),
            "https://api.openai.com/v1/chat/completions"
        );
        assert_eq!(
            std("openai", "https://api.deepseek.com").upstream_url("/v1/responses"),
            "https://api.deepseek.com/v1/responses"
        );
        // magpie：Anthropic 兼容地址 + /v1/messages
        assert_eq!(
            std("anthropic", "https://api.deepseek.com/anthropic").upstream_url("/v1/messages"),
            "https://api.deepseek.com/anthropic/v1/messages"
        );
        assert_eq!(
            std("anthropic", "https://api.anthropic.com").upstream_url("/v1/messages"),
            "https://api.anthropic.com/v1/messages"
        );
        // magpie：AI Studio 的 OpenAI 兼容地址 + /chat/completions；原生地址 + /models/…
        let google = std(
            "gemini",
            "https://generativelanguage.googleapis.com/v1beta/openai",
        );
        assert_eq!(
            google.upstream_url("/v1/chat/completions"),
            "https://generativelanguage.googleapis.com/v1beta/openai/chat/completions"
        );
        assert_eq!(
            google.upstream_url("/v1beta/models/gemini-test:generateContent"),
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-test:generateContent"
        );
    }

    /// magpie 的 `providers.json`：顶层是对象，各预设的地址照 `internal/provider/presets.go` 的写法。
    fn providers() -> Value {
        serde_json::from_str(include_str!("../tests/fixtures/magpie-providers.json")).expect("json")
    }

    fn instances() -> Vec<Instance> {
        map_providers(&providers(), &mut Report::default())
    }

    fn notes(report: &Report) -> Vec<&str> {
        report.notes.iter().map(|(_, note)| note.as_str()).collect()
    }

    #[test]
    fn map_providers_reads_the_object_root_and_skips_what_cannot_move() {
        let mut report = Report::default();
        let instances = map_providers(&providers(), &mut report);
        let got: Vec<(&str, &str, &str)> = instances
            .iter()
            .map(|i| (i.id.as_str(), i.kind, i.base_url.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                ("openai", "openai", "https://api.openai.com"),
                ("anthropic", "anthropic", "https://api.anthropic.com"),
                (
                    "google",
                    "gemini",
                    "https://generativelanguage.googleapis.com/v1beta/openai"
                ),
                ("deepseek", "openai", "https://api.deepseek.com"),
                (
                    "deepseek-anthropic",
                    "anthropic",
                    "https://api.deepseek.com/anthropic"
                ),
            ]
        );
        assert_eq!(
            notes(&report),
            [
                "1 个条目没有上游地址（订阅登录留下的模型勾选），不需要导入",
                "1 个供应商未导入（在 magpie 里已停用）：Spare relay",
                "1 个供应商端点未导入（指向本机回环地址或没有主机名，provider-std 连不上）：ollama",
                "供应商 OpenAI、Anthropic、Google Gemini、DeepSeek 的 API Key 没有迁移：导入后请在「模型与路由」里重新填写",
            ]
        );
    }

    #[test]
    fn map_providers_accepts_a_file_without_providers() {
        let mut report = Report::default();
        assert!(map_providers(&json!({}), &mut report).is_empty());
        assert!(report.notes.is_empty());
        assert!(
            provider_instances(&json!({"id": "  ", "chat": "https://a.example/v1"})).is_empty()
        );
    }

    /// magpie 的 `library.json`：`mcp` 列表覆盖每种会被跳过的情况。
    fn library() -> Value {
        serde_json::from_str(include_str!("../tests/fixtures/magpie-library.json")).expect("json")
    }

    fn mcps() -> Vec<McpImport> {
        map_mcp(&library(), &mut Report::default())
    }

    #[test]
    fn map_mcp_keeps_remote_servers_that_a_zenpie_agent_gets() {
        let mut report = Report::default();
        assert_eq!(
            map_mcp(&library(), &mut report),
            [
                McpImport {
                    id: "context7".into(),
                    label: "Context7".into(),
                    url: "https://mcp.context7.com/mcp".into(),
                    agents: vec!["claude".into(), "codex".into()],
                    needs_auth: false,
                },
                McpImport {
                    id: "design-docs".into(),
                    label: "Design Docs".into(),
                    url: "https://mcp.example.com/docs".into(),
                    agents: vec!["claude".into()],
                    needs_auth: true,
                },
            ]
        );
        assert_eq!(
            notes(&report),
            [
                "2 个MCP 服务未导入（是 stdio 或 SSE 服务，ZenPie 只支持 Streamable HTTP）：filesystem、legacy",
                "1 个MCP 服务未导入（是 magpie 自带的工具或由远程 magpie 转发）：magpie-browser",
                "3 个MCP 服务未导入（已停用，或没有分给 ZenPie 有适配器的 Agent）：shared、off、goose only",
                "2 个MCP 服务未导入（不是公网 HTTPS 地址）：intranet、plain",
                "MCP 服务 Design Docs 的鉴权头或 OAuth 登录没有迁移：导入后请在 MCP 页面重新填写",
            ]
        );
    }

    #[test]
    fn mcp_entries_follow_the_host_rules_for_ids_and_urls() {
        assert_eq!(mcp_id("  My Server.js "), "my-server.js");
        assert_eq!(mcp_id("图床"), "");
        assert_eq!(mcp_id(&"x".repeat(80)).len(), 64);
        let server = |name: &str, url: &str| json!({"name": name, "transport": "http", "url": url, "agents": ["claude"]});
        for name in ["", ".", "..", "///"] {
            assert_eq!(
                mcp_import(&server(name, "https://a.example/mcp")),
                Err(McpSkip::Unnamed),
                "{name:?}"
            );
        }
        for (url, importable) in [
            ("https://mcp.example.com/mcp", true),
            ("http://mcp.example.com/mcp", false),
            ("https://localhost/mcp", false),
            ("https://127.0.0.1:8443/mcp", false),
            ("https://10.0.0.1/mcp", false),
            ("https://172.16.0.1/mcp", false),
            ("https://172.32.0.1/mcp", true),
            ("https://mcp.example.com/mcp#frag", false),
            ("https://mcp.example.com/${TOKEN}", false),
            ("mcp.example.com/mcp", false),
            ("", false),
        ] {
            assert_eq!(mcp_import(&server("srv", url)).is_ok(), importable, "{url}");
        }
    }

    /// 照 ZenPie v0.4.4 的 `gateway.json` 手写的一份节选：还没配过 `instances`，用的是内置供应商。
    fn gateway() -> Value {
        serde_json::from_str(include_str!("../tests/fixtures/gateway.json")).expect("json")
    }

    /// 按计划把键设置作用到 JSON 上（真实落盘由 `tests/wasm.rs` 用宿主执行器验证）。
    fn applied(gateway: &Value, edits: &[Value]) -> Value {
        let mut out = gateway.clone();
        for edit in edits {
            let keys: Vec<&str> = edit["keys"]
                .as_array()
                .expect("keys")
                .iter()
                .map(|k| k.as_str().expect("str"))
                .collect();
            let (last, parents) = keys.split_last().expect("non-empty path");
            let mut node = &mut out;
            for key in parents {
                node = node
                    .as_object_mut()
                    .expect("object")
                    .entry(*key)
                    .or_insert_with(|| json!({}));
            }
            let node = node.as_object_mut().expect("object");
            match &edit["value"] {
                Value::Null => {
                    node.remove(*last);
                }
                value => {
                    node.insert((*last).to_string(), value.clone());
                }
            }
        }
        out
    }

    fn object_keys(value: &Value) -> Vec<&str> {
        let mut keys: Vec<&str> = value
            .as_object()
            .expect("object")
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        keys
    }

    #[test]
    fn plan_import_appends_and_leaves_the_rest_of_gateway_json_alone() {
        let before = gateway();
        let mut report = Report::default();
        let edits = plan_import(&before, &instances(), &mcps(), &mut report).expect("plan");
        let after = applied(&before, &edits);

        assert_eq!(
            edits.iter().map(touched_keys).collect::<Vec<_>>(),
            [
                "plugin_settings.provider-std.default.instances",
                "granted_hosts.provider-std",
                "mcp",
                "granted_hosts.mcp-hub",
            ]
        );
        // 内置的三个被写明，新端点追加在后；与内置供应商同端点的 openai / anthropic / google 不重复
        let merged = after
            .pointer("/plugin_settings/provider-std/default/instances")
            .expect("instances");
        assert_eq!(
            object_keys(merged),
            [
                "anthropic",
                "deepseek",
                "deepseek-anthropic",
                "gemini",
                "openai"
            ]
        );
        assert_eq!(
            merged["deepseek"],
            json!({"kind": "openai", "base_url": "https://api.deepseek.com"})
        );
        assert_eq!(
            merged["gemini"],
            json!({"kind": "gemini", "base_url": "https://generativelanguage.googleapis.com/v1beta/openai"})
        );
        // 其他设置、密文与已启用的插件原样保留
        assert_eq!(
            after.pointer("/plugin_settings/provider-std/default/notes"),
            Some(&json!("keep me"))
        );
        assert_eq!(
            after.pointer("/plugin_settings/router-core/default/strategy"),
            Some(&json!("failover"))
        );
        assert_eq!(
            after.pointer("/keypools/provider-std/openai/keys/0/secret"),
            Some(&json!("enc:v1:not-real"))
        );
        assert_eq!(
            after.pointer("/active_plugins"),
            before.pointer("/active_plugins")
        );
        // 主机授权只增不减：内置供应商的主机不用授权
        assert_eq!(
            after.pointer("/granted_hosts/provider-std"),
            Some(&json!(["mcp.my-company.example", "api.deepseek.com"]))
        );
        // MCP：已有的服务、分配与其他字段都在，新服务按宿主手动新增的形状追加
        let mcp = &after["mcp"];
        assert_eq!(mcp["enabled"], true);
        assert_eq!(mcp["custom"], 7);
        assert_eq!(mcp["servers"][0], before["mcp"]["servers"][0]);
        assert_eq!(
            mcp["servers"][1],
            json!({"id": "context7", "label": "Context7", "url": "https://mcp.context7.com/mcp", "source": {"kind": "manual"}, "auth_headers": []})
        );
        assert_eq!(mcp["assignments"][0], before["mcp"]["assignments"][0]);
        assert_eq!(
            mcp["assignments"][1],
            json!({"id": "context7", "label": "Context7", "enabled": true, "targets": {"mode": "specific", "agents": ["claude", "codex"]}, "load_mode": "dynamic"})
        );
        assert_eq!(mcp["servers"].as_array().expect("servers").len(), 3);
        assert_eq!(mcp["assignments"].as_array().expect("assignments").len(), 3);
        assert_eq!(
            after.pointer("/granted_hosts/mcp-hub"),
            Some(&json!(["mcp.context7.com", "mcp.example.com"]))
        );
        assert_eq!(
            notes(&report),
            [
                "3 个供应商端点未导入（ZenPie 里已有指向同一端点的实例）：openai、anthropic、google",
                "导入 2 个供应商端点、2 个 MCP 服务；确认后请重启 ZenPie",
            ]
        );
    }

    #[test]
    fn plan_import_is_idempotent() {
        let before = gateway();
        let edits =
            plan_import(&before, &instances(), &mcps(), &mut Report::default()).expect("plan");
        let once = applied(&before, &edits);
        let mut report = Report::default();
        let again = plan_import(&once, &instances(), &mcps(), &mut report).expect("plan");
        assert!(again.is_empty(), "{again:?}");
        assert_eq!(
            notes(&report),
            [
                "5 个供应商端点未导入（ZenPie 里已有指向同一端点的实例）：openai、anthropic、google、deepseek、deepseek-anthropic",
                "2 个MCP 服务未导入（ZenPie 里已有同一地址的服务）：Context7、Design Docs",
                "magpie 里没有需要导入的新内容",
            ]
        );
        assert_eq!(
            build_plan(&again),
            json!({"agent": PLUGIN_ID, "operations": []})
        );
    }

    #[test]
    fn plan_import_never_overrides_what_the_user_already_has() {
        let mut before = gateway();
        before["plugin_settings"]["provider-std"]["default"]["instances"] = json!({
            "openai": {"kind": "openai", "base_url": "https://my-relay.example/v1"},
            "deepseek": {"kind": "openai", "base_url": "https://other-relay.example"},
            "gemini": {"kind": "gemini"}
        });
        before["granted_hosts"]["provider-std"] = json!(["API.DEEPSEEK.COM"]);
        before["mcp"]["servers"]
            .as_array_mut()
            .expect("servers")
            .push(json!({"id": "context7", "label": "Other Context7", "url": "https://other.example/mcp"}));
        let edits =
            plan_import(&before, &instances(), &mcps(), &mut Report::default()).expect("plan");
        let after = applied(&before, &edits);

        let merged = &after["plugin_settings"]["provider-std"]["default"]["instances"];
        // 用户自己的 openai / deepseek 不动，magpie 里同 id、不同端点的改用 -2
        assert_eq!(merged["openai"]["base_url"], "https://my-relay.example/v1");
        assert_eq!(
            merged["deepseek"]["base_url"],
            "https://other-relay.example"
        );
        assert_eq!(
            merged["openai-2"],
            json!({"kind": "openai", "base_url": "https://api.openai.com"})
        );
        assert_eq!(
            merged["deepseek-2"],
            json!({"kind": "openai", "base_url": "https://api.deepseek.com"})
        );
        // 用户没有的 anthropic 照常导入；缺地址的内置 gemini 与 magpie 的 google 同端点，不重复
        assert_eq!(
            merged["anthropic"],
            json!({"kind": "anthropic", "base_url": "https://api.anthropic.com"})
        );
        assert_eq!(
            merged["deepseek-anthropic"],
            json!({"kind": "anthropic", "base_url": "https://api.deepseek.com/anthropic"})
        );
        assert_eq!(
            object_keys(merged),
            [
                "anthropic",
                "deepseek",
                "deepseek-2",
                "deepseek-anthropic",
                "gemini",
                "openai",
                "openai-2"
            ]
        );
        // 主机授权不分大小写，已有的不重复加
        assert_eq!(
            edits.iter().map(touched_keys).collect::<Vec<_>>(),
            [
                "plugin_settings.provider-std.default.instances",
                "mcp",
                "granted_hosts.mcp-hub"
            ]
        );
        // MCP 的 id 被别的地址占用时同样改用 -2
        let ids: Vec<&str> = after["mcp"]["servers"]
            .as_array()
            .expect("servers")
            .iter()
            .map(|s| s["id"].as_str().expect("id"))
            .collect();
        assert_eq!(ids, ["existing", "context7", "context7-2", "design-docs"]);
        let targets: Vec<&Value> = after["mcp"]["assignments"]
            .as_array()
            .expect("assignments")
            .iter()
            .skip(1)
            .map(|a| &a["id"])
            .collect();
        assert_eq!(targets, [&json!("context7-2"), &json!("design-docs")]);
    }

    #[test]
    fn plan_import_refuses_to_invent_a_gateway_config() {
        let mut report = Report::default();
        let error = plan_import(&json!({}), &[], &[], &mut report).expect_err("空文件");
        assert!(
            error.message.contains("请先启动一次 ZenPie"),
            "{}",
            error.message
        );
        let error = plan_import(&json!({"schema_version": 2}), &[], &[], &mut report)
            .expect_err("别的版本");
        assert!(
            error.message.contains("schema_version"),
            "{}",
            error.message
        );
        let misshapen = json!({"schema_version": 1, "plugin_settings": {"provider-std": {"default": {"instances": []}}}});
        let error = plan_import(&misshapen, &[], &[], &mut report).expect_err("instances 不是对象");
        assert!(error.message.contains("不是对象"), "{}", error.message);
    }

    #[test]
    fn plan_import_turns_the_mcp_hub_on_only_when_it_adds_servers() {
        let mut before = gateway();
        before["mcp"] = json!({"enabled": false});
        let edits = plan_import(&before, &[], &mcps(), &mut Report::default()).expect("plan");
        assert_eq!(
            edits.iter().map(touched_keys).collect::<Vec<_>>(),
            ["mcp", "granted_hosts.mcp-hub"]
        );
        let after = applied(&before, &edits);
        assert_eq!(after["mcp"]["enabled"], true);
        assert_eq!(
            after["mcp"]["servers"].as_array().expect("servers").len(),
            2
        );
        // 没有 MCP 可导入时不碰 mcp 段，也不顺手打开开关
        let edits = plan_import(&before, &[], &[], &mut Report::default()).expect("plan");
        assert!(edits.is_empty());
    }

    #[test]
    fn the_plan_is_a_valid_syncplan() {
        let edits =
            plan_import(&gateway(), &instances(), &mcps(), &mut Report::default()).expect("plan");
        let plan: zenpie_decl::SyncPlan =
            serde_json::from_value(build_plan(&edits)).expect("SyncPlan");
        assert_eq!(plan.agent, PLUGIN_ID);
        let [
            zenpie_decl::SyncOp::EditStructured {
                path,
                format,
                edits,
            },
        ] = plan.operations.as_slice()
        else {
            panic!("{:?}", plan.operations);
        };
        assert_eq!(path, GATEWAY_JSON);
        assert_eq!(*format, zenpie_decl::StructuredFormat::Jsonc);
        assert_eq!(edits.len(), 4);
        assert_eq!(
            edits[0].keys,
            ["plugin_settings", PROVIDER_STD, "default", "instances"]
        );
        assert_eq!(
            build_plan(&[]),
            json!({"agent": PLUGIN_ID, "operations": []})
        );
    }

    #[test]
    fn describe_only_uses_layouts_and_nodes_the_desktop_knows() {
        let page = describe();
        let layout: zenpie_decl::PageLayout =
            serde_json::from_value(page["layout"].clone()).expect("layout");
        zenpie_decl::validate_layout(&layout).expect("layout");
        let nodes: Vec<zenpie_decl::DeclNode> =
            serde_json::from_value(page["nodes"].clone()).expect("nodes");
        assert_eq!(nodes.len(), 2);
        for node in &nodes {
            zenpie_decl::validate_tree(node).expect("tree");
            assert_ne!(node.kind_str(), "unknown", "{node:?}");
        }
        assert_eq!(list_agents()[0]["id"], AGENT_ID);
    }

    #[test]
    fn url_host_handles_ports_userinfo_and_ipv6() {
        for (url, host) in [
            ("https://api.openai.com/v1", Some("api.openai.com")),
            ("http://localhost:11434/v1", Some("localhost")),
            (
                "https://user:pw@mcp.example.com:8443/mcp",
                Some("mcp.example.com"),
            ),
            ("https://[::1]:8443/mcp", Some("::1")),
            ("https://EXAMPLE.com.", Some("example.com")),
            ("https:///path", None),
            ("api.openai.com", None),
        ] {
            assert_eq!(url_host(url).as_deref(), host, "{url}");
        }
        for (host, local) in [
            ("localhost", true),
            ("a.localhost", true),
            ("127.0.0.1", true),
            ("0.0.0.0", true),
            ("::1", true),
            ("api.openai.com", false),
            ("172.32.0.1", false),
        ] {
            assert_eq!(is_loopback(host), local, "{host}");
        }
        for (host, private) in [
            ("10.1.2.3", true),
            ("172.16.0.1", true),
            ("172.31.255.1", true),
            ("192.168.1.5", true),
            ("169.254.169.254", true),
            ("100.64.0.1", true),
            ("fc00::1", true),
            ("fd12::1", true),
            ("fe80::1", true),
            ("172.32.0.1", false),
            ("100.128.0.1", false),
            ("8.8.8.8", false),
            ("mcp.example.com", false),
        ] {
            assert_eq!(is_private_network(host), private, "{host}");
        }
    }
}
