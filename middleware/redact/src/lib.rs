//! `middleware-redact`：推理请求脱敏中间件（`middleware` 多例槽位）。
//!
//! 请求发往上游前，把密钥、令牌、邮箱、电话、身份证号、主机名、IP、MAC 地址和自定义正则命中的值换成 `{{KIND_xxxxxxxx}}`
//! 占位符，把用户名和自定义词换成
//! 纯字母假词，并在系统提示末尾要求模型原样保留它们；响应回来时（非流式 JSON 与 SSE 流式）换回原文。
//!
//! - 占位符 = 插件密钥对原文做 HMAC-SHA256 后截断，同一原文在任何请求里都相同；密钥首次运行时生成并存进插件存储。
//! - 当次请求的映射用插件密钥经 AES-256-GCM-SIV 加密（`request_id` 作附加认证数据）后放进 `middleware_meta`；
//!   同时在本机隔离存储中加密保留最近 64 条替换记录（供设置页展示「最近脱敏替换明细」，并在多轮续聊或 `meta` 缺省时兜底还原）。
//! - 从家目录路径识别出的用户名缓存在插件存储里（只在本机），用于替换单独出现的用户名。
//! - 不短于 256 字节的文字字段按「插件密钥对设置指纹 + 字段原文的 HMAC」缓存替换结果，只在实例内存里，
//!   Agent 每轮重发的旧消息不再重新扫描。
//!
//! 设置（模块 `default`，切换后下一个请求生效）：
//!
//! ```json
//! {
//!   "types": {
//!     "secret": true, "email": true, "phone": true, "idcard": true, "username": true,
//!     "hostname": true, "ip": true, "mac": true, "custom": true, "custom_pattern": true
//!   },
//!   "hostnames": ["build-07.corp.example"],
//!   "custom_words": ["Nebulon"],
//!   "custom_patterns": ["password=(\\S+)"]
//! }
//! ```

mod cache;
mod crypto;
mod dry_run;
mod history;
mod redact;
mod restore;

use std::collections::BTreeMap;

use serde_json::{Value, json};
use zenpie_plugins_kit::{b64_decode, b64_encode};

pub use cache::FieldCache;
pub use crypto::{Key, derive_master};
use dry_run::DEFAULT_DRY_RUN_SAMPLE;
pub use dry_run::dry_run_text;
pub use history::{
    MAX_HISTORY_ITEMS, ReplacementRecord, backfill_request_time, build_combined_restore_map,
    build_redact_summary, build_restore_event, decode_history, encode_history, extract_time_label,
    merge_history, parse_http_date_utc,
};
pub use redact::{
    Kind, MAX_PATTERN_CHARS, MAX_PATTERNS, PatternError, Protocol, Redacted, ReplacedItem,
    Settings, redact_body,
};
pub use restore::{Restore, Sse, restore_json, restore_json_with_counts};

/// 宿主以插件 id 为键合并 meta。
pub const PLUGIN_ID: &str = "middleware-redact";

/// 宿主单中间件 meta 上限 64 KiB，留出余量。
const META_LIMIT: usize = 60 * 1024;

/// on-request 的 meta：各类型替换次数，以及密封后的映射（超过上限时省略，第二项为 `false`）。
pub fn request_meta(key: &Key, request_id: &str, r: &Redacted) -> (Value, bool) {
    let plain = serde_json::to_vec(&r.map).unwrap_or_default();
    let sealed = b64_encode(&crypto::seal(key, request_id, &plain));
    // `sealed` 为纯 ASCII Base64，不含 JSON 转义字符，直接按字节数判定上限，避免 60 KiB 二次序列化。
    let counts_len = serde_json::to_vec(&r.counts).map_or(2, |b| b.len());
    const ENVELOPE_OVERHEAD: usize = r#"{"replaced":,"sealed":""}"#.len();
    if ENVELOPE_OVERHEAD + counts_len + sealed.len() <= META_LIMIT {
        (json!({"replaced": r.counts, "sealed": sealed}), true)
    } else {
        (json!({"replaced": r.counts}), false)
    }
}

/// on-response：从 meta 解开本次请求的映射。
pub fn open_meta(key: &Key, request_id: &str, meta: &Value) -> Option<BTreeMap<String, String>> {
    let sealed = b64_decode(meta["sealed"].as_str()?)?;
    serde_json::from_slice(&crypto::open(key, request_id, &sealed)?).ok()
}

/// 自定义正则无效时直接拒绝请求的响应（短路，不依赖管线的 on_error 策略）；只写序号和原因，不回显正则原文。
pub fn reject_invalid_pattern(e: &PatternError) -> (u16, Value) {
    let message = format!("{PLUGIN_ID}：{e}，请求已拒绝；请在插件设置里修正后重试");
    (
        400,
        json!({"type": "error", "error": {
            "type": "invalid_request_error",
            "code": "middleware_redact_invalid_pattern",
            "message": message,
            "plugin_id": PLUGIN_ID,
        }}),
    )
}

/// 运行期实例脱敏统计（用于 `StatusView` 展示，仅存聚合计数，不保存原文）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RedactStats {
    pub requests_redacted: u64,
    pub values_replaced: u64,
    pub by_kind: [u64; Kind::ALL.len()],
}

impl RedactStats {
    /// 空统计初始值。
    pub const fn new() -> Self {
        Self {
            requests_redacted: 0,
            values_replaced: 0,
            by_kind: [0; Kind::ALL.len()],
        }
    }

    /// 累加单次请求的各类替换次数。
    pub fn record(&mut self, counts: &BTreeMap<&'static str, u64>) {
        let mut total = 0u64;
        for (idx, kind) in Kind::ALL.iter().enumerate() {
            let n = counts.get(kind.key()).copied().unwrap_or(0);
            self.by_kind[idx] = self.by_kind[idx].saturating_add(n);
            total = total.saturating_add(n);
        }
        self.requests_redacted = self.requests_redacted.saturating_add(1);
        self.values_replaced = self.values_replaced.saturating_add(total);
    }

    /// 按类型汇总的可读文本（无命中时返回 `"暂无"`）。
    pub fn kind_summary(&self) -> String {
        let parts: Vec<String> = Kind::ALL
            .iter()
            .enumerate()
            .filter_map(|(idx, kind)| {
                let n = self.by_kind[idx];
                (n > 0).then(|| format!("{} {n}", kind_label(kind.key())))
            })
            .collect();
        if parts.is_empty() {
            "暂无".to_string()
        } else {
            parts.join(" · ")
        }
    }
}

fn kind_label(key: &str) -> &str {
    match key {
        "secret" => "密钥",
        "email" => "邮箱",
        "phone" => "电话",
        "idcard" => "身份证号",
        "username" => "用户名",
        "hostname" => "主机名",
        "ip" => "IP",
        "mac" => "MAC",
        "custom" => "自定义词",
        "custom_pattern" => "自定义正则",
        other => other,
    }
}

/// 设置页（纯函数，兼容 1.0 `layout`/`nodes` 与 `zenpie-decl 1.1` `config_schema`/`actions`/`status`）。
pub fn describe(cfg: &Settings, known_users: usize) -> Value {
    describe_with_history(cfg, known_users, RedactStats::default(), &[])
}

/// 带实时脱敏计数的声明式界面描述。
pub fn describe_with_stats(cfg: &Settings, known_users: usize, stats: RedactStats) -> Value {
    describe_with_history(cfg, known_users, stats, &[])
}

/// 带实时脱敏计数与最近脱敏替换明细表的声明式界面描述。
pub fn describe_with_history(
    cfg: &Settings,
    known_users: usize,
    stats: RedactStats,
    recent_history: &[ReplacementRecord],
) -> Value {
    let row = |label: &str, k: Kind, how: &str| {
        json!({"type": "key_value",
               "label": format!("{label}（types.{}）", k.key()),
               "value": format!("{}：{how}", if cfg.on(k) { "开启" } else { "关闭" })})
    };
    let list =
        |items: &[String]| -> Vec<Vec<String>> { items.iter().map(|s| vec![s.clone()]).collect() };
    let mut notices = Vec::new();
    let mut valid_patterns = 0usize;
    let patterns: Vec<Vec<String>> = cfg
        .patterns
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let state = match &p.compiled {
                Ok(_) => {
                    valid_patterns += 1;
                    "有效".to_string()
                }
                Err(e) => {
                    notices.push(format!("第 {} 条自定义正则无效：{e}", i + 1));
                    format!("无效：{e}")
                }
            };
            let source = p.source.clone().unwrap_or_else(|| "（不是字符串）".into());
            vec![(i + 1).to_string(), source, state]
        })
        .collect();

    let enabled_count = Kind::ALL.iter().filter(|&&k| cfg.on(k)).count();
    let has_invalid_pattern = cfg.pattern_error().is_some();
    let status_tone = if has_invalid_pattern {
        "error"
    } else if !notices.is_empty() {
        "warn"
    } else {
        "ok"
    };
    let status_summary = if has_invalid_pattern {
        format!(
            "自定义正则有误（{valid_patterns} / {} 条有效），已暂停放行对话请求",
            cfg.patterns.len()
        )
    } else {
        format!(
            "已开启 {enabled_count} / {} 项脱敏 · 最近记录 {} 条替换明细 · 已识别 {known_users} 个本机用户名",
            Kind::ALL.len(),
            recent_history.len()
        )
    };

    let bool_field = |k: Kind, label: &str, desc: &str| -> Value {
        json!({
            "key": format!("type_{}", k.key()),
            "label": label,
            "description": desc,
            "group": "识别类型",
            "kind": { "type": "bool" },
            "default": true,
        })
    };

    json!({
        "layout": "form_settings",
        "nodes": [
            history::history_section_node(recent_history),
            {"type": "section", "title": "识别类型（默认全部开启，切换后下一个请求生效）", "children": [
                {"type": "form", "children": [
                    row("密钥与令牌", Kind::Secret, "sk-、sk-ant-、ghp_ / github_pat_、AWS、Bearer、JWT 等，换成 {{SECRET_xxxxxxxx}}"),
                    row("邮箱", Kind::Email, "常见邮箱格式，含 git 作者行与 noreply 地址，换成 {{EMAIL_xxxxxxxx}}"),
                    row("电话", Kind::Phone, "大陆手机号（可带 +86 / 86 前缀与空格、横线）和 + 国家码的国际号码，换成 {{PHONE_xxxxxxxx}}"),
                    row("身份证号", Kind::IdCard, "18 位大陆居民身份证号，出生日期与校验位都要合法，换成 {{IDCARD_xxxxxxxx}}"),
                    row("用户名", Kind::Username, "从家目录路径自动识别，同一请求里单独出现的也替换，换成纯字母假词"),
                    row("主机名", Kind::Hostname, "按 hostnames 列表整词匹配，换成 {{HOSTNAME_xxxxxxxx}}"),
                    row("IP 地址", Kind::Ip, "IPv4 / IPv6，内网和公网都算，本机地址（127.0.0.1 / ::1）与 0.0.0.0 不换，换成 {{IP_xxxxxxxx}}"),
                    row("MAC 地址", Kind::Mac, "冒号或横线分隔的 6 组十六进制，全 0 与广播地址不换，换成 {{MAC_xxxxxxxx}}"),
                    row("自定义词", Kind::Custom, "按 custom_words 列表整词匹配，换成纯字母假词"),
                    row("自定义正则", Kind::CustomPattern, "按 custom_patterns 匹配，有捕获组时只换第 1 组，短于 3 个字符的不换，换成 {{CUSTOM_xxxxxxxx}}")
                ]}
            ]},
            {"type": "section", "title": "主机名（hostnames）", "children": [
                {"type": "table", "columns": ["主机名"], "rows": list(&cfg.hostnames)}
            ]},
            {"type": "section", "title": "自定义词（custom_words）", "children": [
                {"type": "table", "columns": ["词"], "rows": list(&cfg.custom_words)}
            ]},
            {"type": "section", "title": format!("自定义正则（custom_patterns，最多 {MAX_PATTERNS} 条，每条不超过 {MAX_PATTERN_CHARS} 个字符；有无效的会拒绝请求）"), "children": [
                {"type": "table", "columns": ["序号", "正则", "状态"], "rows": patterns}
            ]},
            {"type": "section", "title": "工作方式", "children": [
                {"type": "key_value", "label": "替换与还原", "value": "请求发往模型前先替换敏感信息，收到普通 JSON 或 SSE 流式回复后自动换回原文"},
                {"type": "key_value", "label": "跨轮次还原", "value": "结合单次加密映射与本机加密的最近替换记录，多轮续聊或跨块转义路径也能可靠还原"},
                {"type": "key_value", "label": "重复字段加速", "value": "重复出现的长文本复用上次替换结果，仅存内存（单实例上限 32 MB，修改设置即清空）"},
                {"type": "key_value", "label": "还原失败处理", "value": "模型完全改坏了占位符且找不到对应项时原样返回，日志仅记录次数与占位符，不泄露原文"},
                {"type": "key_value", "label": "已识别的用户名", "value": format!("{known_users} 个（仅保存在本机插件存储中）")},
                {"type": "key_value", "label": "生效范围", "value": "模型对话请求（出错时默认拦截，防止泄露原文）"}
            ]}
        ],
        "config_schema": {
            "title": "隐私脱敏规则",
            "description": "在对话发往模型前自动将敏感信息替换为占位符，收到模型回复后再自动还原。",
            "module": "default",
            "fields": [
                bool_field(Kind::Secret, "密钥与令牌", "自动隐藏 sk-*、ghp_*、AWS 密钥、Bearer 令牌和 JWT 等凭据。"),
                bool_field(Kind::Email, "邮箱地址", "自动隐藏常见邮箱、Git 作者行及 noreply 地址。"),
                bool_field(Kind::Phone, "手机与电话号码", "自动隐藏中国大陆手机号及带国家区号的国际电话号码。"),
                bool_field(Kind::IdCard, "身份证号", "自动隐藏合法的 18 位中国大陆居民身份证号。"),
                bool_field(Kind::Username, "本机用户名", "从本机目录路径自动识别用户名，并替换同一请求中出现的用户名。"),
                bool_field(Kind::Hostname, "自定义主机名", "按下方主机名列表整词替换。"),
                bool_field(Kind::Ip, "IP 地址", "自动隐藏公网和内网 IPv4 / IPv6 地址（不替换 127.0.0.1 等本机地址）。"),
                bool_field(Kind::Mac, "MAC 地址", "自动隐藏冒号或横线分隔的网卡 MAC 地址。"),
                bool_field(Kind::Custom, "自定义敏感词", "按下方敏感词列表整词替换。"),
                bool_field(Kind::CustomPattern, "自定义正则", "按下方自定义正则表达式匹配替换（有捕获组时只替换第 1 组）。"),
                {
                    "key": "hostnames",
                    "label": "主机名列表",
                    "description": "需要隐藏的内网或敏感主机名，将替换为 {{HOSTNAME_*}}。",
                    "group": "自定义列表",
                    "kind": { "type": "string_list" }
                },
                {
                    "key": "custom_words",
                    "label": "敏感词列表",
                    "description": "需要隐藏的项目代号或内部名称，将替换为随机假词。",
                    "group": "自定义列表",
                    "kind": { "type": "string_list" }
                },
                {
                    "key": "custom_patterns",
                    "label": "自定义正则表达式",
                    "description": format!("最多 {MAX_PATTERNS} 条（每条不超过 {MAX_PATTERN_CHARS} 个字符）；开启后若存在语法错误将阻止发送请求以防泄露。"),
                    "group": "自定义列表",
                    "kind": { "type": "string_list" }
                }
            ]
        },
        "actions": [
            {
                "id": "test_redact",
                "label": "测试脱敏效果",
                "description": "在本地模拟测试当前脱敏与还原规则，不会向任何模型发送数据。",
                "style": "primary",
                "inputs": [
                    {
                        "key": "sample_text",
                        "label": "测试文本",
                        "description": "粘贴包含密钥、邮箱、IP 或自定义敏感词的示例文本。",
                        "kind": { "type": "multiline_text" },
                        "required": true,
                        "default": DEFAULT_DRY_RUN_SAMPLE,
                        "placeholder": "例如：联系 alice@corp.example，密钥 sk-test-1234567890abcdef"
                    }
                ]
            },
            {
                "id": "clear_history",
                "label": "清空替换记录",
                "description": "清空本机保存的最近脱敏替换明细表与跨轮次还原缓存。",
                "style": "danger",
                "confirm": "确定要清空最近脱敏替换记录吗？清空后历史轮次中的旧占位符将不再跨请求还原。"
            },
            {
                "id": "clear_known_users",
                "label": "清除已记录的本机用户名",
                "description": "删除从本机目录路径中自动学到的用户名记录。",
                "style": "danger",
                "confirm": "确定要清空本地保存的用户名记录吗？后续请求会自动重新学习。"
            }
        ],
        "status": {
            "summary": status_summary,
            "tone": status_tone,
            "items": [
                {
                    "label": "已开启脱敏项",
                    "value": format!("{enabled_count} / {}", Kind::ALL.len()),
                    "tone": if enabled_count > 0 { "ok" } else { "warn" },
                    "mono": true
                },
                {
                    "label": "自定义正则",
                    "value": format!("{valid_patterns} / {} 条有效", cfg.patterns.len()),
                    "tone": if has_invalid_pattern { "error" } else { "neutral" },
                    "mono": true
                },
                {
                    "label": "主机名 / 敏感词",
                    "value": format!("{} / {}", cfg.hostnames.len(), cfg.custom_words.len()),
                    "tone": "neutral",
                    "mono": true
                },
                {
                    "label": "已识别本机用户名",
                    "value": known_users.to_string(),
                    "tone": "neutral",
                    "mono": true
                },
                {
                    "label": "最近替换记录",
                    "value": format!("{} 条", recent_history.len()),
                    "tone": "neutral",
                    "mono": true
                },
                {
                    "label": "本次运行累计脱敏",
                    "value": format!("{} 次请求 / {} 处内容", stats.requests_redacted, stats.values_replaced),
                    "tone": "neutral",
                    "mono": true
                },
                {
                    "label": "各类命中统计",
                    "value": stats.kind_summary(),
                    "tone": "neutral",
                    "mono": false
                }
            ],
            "notices": notices
        }
    })
}

zenpie_plugin::abi_section!("middleware-plugin");
zenpie_plugin::export!("middleware", "on-request", on_request);
zenpie_plugin::export!("middleware", "on-response", on_response);
zenpie_plugin::export!("ui-decl", "describe", ui_describe);
zenpie_plugin::export!("ui-decl", "render-view", ui_describe);
zenpie_plugin::export!("ui-decl", "invoke-action", ui_invoke_action);

#[cfg(target_arch = "wasm32")]
mod wasm {
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;
    use std::rc::Rc;

    use zenpie_plugin::guest::host;
    use zenpie_plugin::{PluginError, result};
    use zenpie_plugins_kit::net::{cas_pack, cas_unpack};
    use zenpie_plugins_kit::wasm::settings;
    use zenpie_plugins_kit::{action_call, header, header_value, str_of, without_headers};

    use super::*;

    const KEY_STORE: &str = "hmac-key";
    const USERS_STORE: &str = "usernames.json";
    const HISTORY_STORE: &str = "history.bin";
    const CHUNK: usize = 16 * 1024;
    const CAS_MAX_RETRIES: usize = 8;
    /// meta 放不下映射时退回实例内存，最多留最近这么多个请求。
    const RECENT_MAX: usize = 32;

    thread_local! {
        static KEY: Cell<Option<Key>> = const { Cell::new(None) };
        static RECENT: RefCell<VecDeque<(String, BTreeMap<String, String>)>> =
            const { RefCell::new(VecDeque::new()) };
        /// 按字段缓存的替换结果，只在本实例内存里。
        static CACHE: RefCell<FieldCache> = RefCell::new(FieldCache::default());
        static STATS: Cell<RedactStats> = const { Cell::new(RedactStats::new()) };
        /// 缓存已编译正则的设置对象，设置未变化时跳过重复 `Regex::new`。
        static CACHED_SETTINGS: RefCell<Option<(Value, Rc<Settings>)>> = const { RefCell::new(None) };
        /// 缓存最近一次从 `storage` 解密的替换历史（仅在原始密文字节一致时直接命中，保证多实例与清空动作一致）。
        static CACHED_HISTORY: RefCell<Option<(Vec<u8>, Vec<ReplacementRecord>)>> =
            const { RefCell::new(None) };
    }

    fn current_settings() -> Rc<Settings> {
        let raw = settings("default");
        CACHED_SETTINGS.with_borrow_mut(|slot| {
            if let Some((prev_raw, parsed)) = slot.as_ref()
                && *prev_raw == raw
            {
                return Rc::clone(parsed);
            }
            let parsed = Rc::new(Settings::parse(&raw));
            *slot = Some((raw, Rc::clone(&parsed)));
            parsed
        })
    }

    fn load_key() -> Result<Option<Key>, PluginError> {
        if let Some(k) = KEY.get() {
            return Ok(Some(k));
        }
        let Some(bytes) = host::storage_read(KEY_STORE)? else {
            return Ok(None);
        };
        let k: Key = bytes
            .as_slice()
            .try_into()
            .map_err(|_| PluginError::internal("插件存储里的密钥长度不对"))?;
        KEY.set(Some(k));
        Ok(Some(k))
    }

    /// 首次运行：派生密钥并写入存储。这里不缓存，下次从存储读，
    /// 并发的首个请求各自生成时以最后写入的那把为准。
    fn create_key(request_id: &str, body: &[u8]) -> Result<Key, PluginError> {
        let k = crypto::derive_master(request_id, body);
        host::storage_write(KEY_STORE, &k)?;
        Ok(k)
    }

    fn remember(request_id: &str, map: BTreeMap<String, String>) {
        RECENT.with_borrow_mut(|q| {
            if let Some(pos) = q.iter().position(|(id, _)| id == request_id) {
                q.remove(pos);
            } else if q.len() >= RECENT_MAX {
                q.pop_front();
            }
            q.push_back((request_id.to_string(), map));
        });
    }

    fn recall(request_id: &str) -> Option<BTreeMap<String, String>> {
        RECENT.with_borrow(|q| {
            q.iter()
                .rev()
                .find(|(id, _)| id == request_id)
                .map(|(_, m)| m.clone())
        })
    }

    fn recent_snapshot() -> Vec<(String, BTreeMap<String, String>)> {
        RECENT.with_borrow(|q| q.iter().cloned().collect())
    }

    fn read_users_cas() -> (u64, Vec<String>) {
        let Ok(Some(raw)) = host::storage_read(USERS_STORE) else {
            return (0, Vec::new());
        };
        let (ver, body) = cas_unpack(&raw);
        let users = serde_json::from_slice::<Vec<String>>(body).unwrap_or_default();
        (ver, users)
    }

    fn known_users() -> Vec<String> {
        read_users_cas().1
    }

    /// 乐观 CAS 合并新识别出的本机用户名，避免并发请求互相覆盖。
    fn merge_users_cas(learned: &[String]) -> Result<(), PluginError> {
        for attempt in 0..CAS_MAX_RETRIES {
            let (ver, mut stored) = read_users_cas();
            let before_len = stored.len();
            for u in learned {
                if !stored.iter().any(|existing| existing == u) {
                    stored.push(u.clone());
                }
            }
            if stored.len() == before_len {
                return Ok(());
            }
            let drop = stored.len().saturating_sub(crate::redact::MAX_KNOWN_USERS);
            stored.drain(..drop);
            let payload = serde_json::to_vec(&stored).unwrap_or_default();
            match host::storage_write(USERS_STORE, &cas_pack(ver, &payload)) {
                Ok(()) => return Ok(()),
                Err(e) if e.code == "state-mismatch" && attempt + 1 < CAS_MAX_RETRIES => continue,
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    fn read_history_cas(key: &Key) -> (u64, Vec<ReplacementRecord>) {
        let Ok(Some(raw)) = host::storage_read(HISTORY_STORE) else {
            CACHED_HISTORY.with_borrow_mut(|slot| *slot = None);
            return (0, Vec::new());
        };
        CACHED_HISTORY.with_borrow_mut(|slot| {
            let (ver, body) = cas_unpack(&raw);
            if let Some((prev_raw, cached)) = slot.as_ref()
                && prev_raw.as_slice() == raw.as_slice()
            {
                return (ver, cached.clone());
            }
            let decoded = decode_history(key, body);
            *slot = Some((raw, decoded.clone()));
            (ver, decoded)
        })
    }

    fn load_history() -> Vec<ReplacementRecord> {
        let Ok(Some(key)) = load_key() else {
            return Vec::new();
        };
        read_history_cas(&key).1
    }

    /// 乐观 CAS 合并本次请求的脱敏替换记录（主密钥密封落盘，供界面查看与跨轮次还原兜底）。
    fn merge_history_cas(
        key: &Key,
        incoming: &[ReplacedItem],
        request_id: &str,
        time_label: Option<&str>,
    ) -> Result<(), PluginError> {
        if incoming.is_empty() {
            return Ok(());
        }
        for attempt in 0..CAS_MAX_RETRIES {
            let (ver, mut stored) = read_history_cas(key);
            merge_history(&mut stored, incoming, request_id, time_label);
            let sealed = encode_history(key, &stored);
            let packed = cas_pack(ver, &sealed);
            match host::storage_write(HISTORY_STORE, &packed) {
                Ok(()) => return Ok(()),
                Err(e) if e.code == "state-mismatch" && attempt + 1 < CAS_MAX_RETRIES => continue,
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    /// 收到上游响应的 `Date` 头时，为刚记录且尚无精确时间的条目补填可读时间（尽力而为，不阻断响应）。
    fn backfill_history_time_cas(key: &Key, request_id: &str, time_label: &str) {
        for attempt in 0..CAS_MAX_RETRIES {
            let (ver, mut stored) = read_history_cas(key);
            if !backfill_request_time(&mut stored, request_id, time_label) {
                return;
            }
            let sealed = encode_history(key, &stored);
            match host::storage_write(HISTORY_STORE, &cas_pack(ver, &sealed)) {
                Ok(()) => return,
                Err(e) if e.code == "state-mismatch" && attempt + 1 < CAS_MAX_RETRIES => continue,
                Err(_) => return,
            }
        }
    }

    fn pass() -> Value {
        json!({"req": null, "short-circuit": null, "meta": null})
    }

    pub fn on_request(args: Value) -> Option<Value> {
        result((|| {
            let (ctx, req) = (&args["ctx"], &args["req"]);
            if str_of(ctx, "surface") != "inference" {
                return Ok(pass());
            }
            let proto = ctx
                .get("protocol")
                .and_then(Value::as_str)
                .and_then(Protocol::parse)
                .or_else(|| Protocol::of(str_of(req, "url")));
            let (Some(proto), Some(handle)) = (proto, req["body"].as_u64()) else {
                return Ok(pass());
            };
            let request_id = str_of(ctx, "request_id");
            let cfg = current_settings();
            if let Some(e) = cfg.pattern_error() {
                host::log(
                    3,
                    &format!(
                        "request_id={request_id} custom_patterns 第 {} 条无效，请求已拒绝",
                        e.index
                    ),
                );
                let (status, body) = reject_invalid_pattern(&e);
                let body = host::body_from_bytes(body.to_string().as_bytes());
                return Ok(json!({
                    "req": null,
                    "short-circuit": {
                        "status": status,
                        "headers": [header("content-type", "application/json")],
                        "body": body,
                    },
                    "meta": null,
                }));
            }
            let raw = host::body_read_all(handle as u32)?;
            let key = match load_key()? {
                Some(k) => k,
                None => create_key(request_id, &raw)?,
            };
            let mut users = known_users();
            let before = users.clone();
            let out =
                CACHE.with_borrow_mut(|c| redact_body(proto, &raw, &key, &cfg, &mut users, c));
            if users != before {
                merge_users_cas(&users)?;
            }
            let Some(r) = out else {
                return Ok(pass());
            };
            let mut st = STATS.get();
            st.record(&r.counts);
            STATS.set(st);

            let time_label = extract_time_label(ctx, &req["headers"]);
            let _ = merge_history_cas(&key, &r.items, request_id, time_label.as_deref());
            let (log_msg, event) = history::build_redact_summary(request_id, &r);
            host::log(2, &log_msg);
            host::emit("default", &event);

            let (meta, sealed) = request_meta(&key, request_id, &r);
            remember(request_id, r.map);
            let _ = sealed;
            let body = host::body_from_bytes(&r.body);
            Ok(json!({
                "req": {"method": req["method"], "url": req["url"], "body": body},
                "short-circuit": null,
                "meta": meta,
            }))
        })())
    }

    fn is_explicitly_binary_content_type(ctype: &str) -> bool {
        let main = ctype.split(';').next().unwrap_or_default().trim();
        matches!(
            main.split('/').next().unwrap_or_default(),
            "image" | "audio" | "video" | "font"
        ) || matches!(
            main,
            "application/pdf" | "application/zip" | "application/gzip" | "application/wasm"
        )
    }

    fn looks_like_sse(trimmed: &[u8]) -> bool {
        trimmed.starts_with(b"data:")
            || trimmed.starts_with(b"event:")
            || trimmed.starts_with(b":")
            || trimmed.starts_with(b"id:")
            || trimmed.starts_with(b"retry:")
    }

    pub fn on_response(args: Value) -> Option<Value> {
        let (ctx, resp) = (&args["ctx"], &args["resp"]);
        let passthrough = || result(Ok(resp.clone()));
        let status = resp["status"].as_u64().unwrap_or(0);
        if !(200..300).contains(&status) {
            return passthrough();
        }
        let headers = &resp["headers"];
        let ctype = header_value(headers, "content-type")
            .unwrap_or_default()
            .to_ascii_lowercase();
        let encoded = header_value(headers, "content-encoding")
            .map(|e| e.trim().to_ascii_lowercase())
            .is_some_and(|e| !e.is_empty() && e != "identity");
        if encoded || is_explicitly_binary_content_type(&ctype) {
            return passthrough();
        }

        let meta = &ctx["middleware_meta"][PLUGIN_ID];
        let request_id = str_of(ctx, "request_id");
        let key = load_key().ok().flatten();
        if !meta.is_null()
            && let (Some(k), Some(ts)) = (key.as_ref(), extract_time_label(ctx, headers))
        {
            backfill_history_time_cas(k, request_id, &ts);
        }

        let current_map = (!meta.is_null())
            .then(|| {
                key.as_ref()
                    .and_then(|k| open_meta(k, request_id, meta))
                    .or_else(|| recall(request_id))
            })
            .flatten();
        let history_records = key
            .as_ref()
            .map(|k| read_history_cas(k).1)
            .unwrap_or_default();
        let recent = recent_snapshot();
        let combined = build_combined_restore_map(&history_records, &recent, current_map);
        if combined.is_empty() {
            if !meta.is_null() {
                host::log(
                    3,
                    &format!("request_id={request_id} 取不到本次请求的还原映射，响应原样透传"),
                );
            }
            return passthrough();
        }

        let explicit_sse = ctype.contains("text/event-stream");
        let expect_json = ctype.contains("json");
        let r = Restore::new(combined);
        let upstream = resp["body"].as_u64().unwrap_or(0) as u32;
        let (reader, writer) = host::body_new_pipe();
        // 先交出响应头，之后边读边写；非流式 JSON 也走这里，读上游不占用中间件的调用时限
        host::early_return(&json!({"ok": {
            "status": status,
            "headers": without_headers(headers, &["content-length"]),
            "body": reader,
        }}));
        let outcome = pump_response(&r, explicit_sse, expect_json, upstream, writer);
        host::body_drop(upstream);
        match outcome {
            Ok((restored, miss)) => {
                if restored > 0 || miss > 0 {
                    host::emit(
                        "default",
                        &history::build_restore_event(request_id, restored, miss),
                    );
                }
                if restored > 0 {
                    host::log(
                        2,
                        &format!("request_id={request_id} 响应已还原 {restored} 处脱敏内容"),
                    );
                }
                if miss > 0 {
                    host::log(
                        3,
                        &format!("request_id={request_id} 有 {miss} 处占位符未能还原，已原样透传"),
                    );
                }
                host::body_finish(writer, None);
            }
            Err(e) => host::body_finish(writer, Some(&e)),
        }
        None
    }

    fn pump_response(
        r: &Restore,
        explicit_sse: bool,
        expect_json: bool,
        upstream: u32,
        writer: u32,
    ) -> Result<(u64, u64), PluginError> {
        if explicit_sse {
            return pump_sse(r, None, upstream, writer);
        }
        let mut buf = vec![0u8; CHUNK];
        let mut prefix = Vec::new();
        while let Some(n) = host::body_read_chunk(upstream, &mut buf)? {
            if n == 0 {
                continue;
            }
            prefix.extend_from_slice(&buf[..n]);
            let trimmed_start = prefix
                .iter()
                .position(|b| !b.is_ascii_whitespace())
                .unwrap_or(prefix.len());
            if trimmed_start < prefix.len() || prefix.len() >= 64 {
                break;
            }
        }
        if prefix.is_empty() {
            return Ok((0, 0));
        }
        let trimmed = match prefix.iter().position(|b| !b.is_ascii_whitespace()) {
            Some(pos) => &prefix[pos..],
            None => &[],
        };
        if looks_like_sse(trimmed) {
            return pump_sse(r, Some(&prefix), upstream, writer);
        }
        if expect_json || trimmed.starts_with(b"{") || trimmed.starts_with(b"[") {
            while let Some(n) = host::body_read_chunk(upstream, &mut buf)? {
                prefix.extend_from_slice(&buf[..n]);
            }
            let mut restored = 0;
            let mut miss = 0;
            let out =
                restore_json_with_counts(r, &prefix, &mut restored, &mut miss).unwrap_or(prefix);
            host::body_write_chunk(writer, &out)?;
            return Ok((restored, miss));
        }
        host::body_write_chunk(writer, &prefix)?;
        while let Some(n) = host::body_read_chunk(upstream, &mut buf)? {
            if n > 0 {
                host::body_write_chunk(writer, &buf[..n])?;
            }
        }
        Ok((0, 0))
    }

    fn pump_sse(
        r: &Restore,
        first_chunk: Option<&[u8]>,
        upstream: u32,
        writer: u32,
    ) -> Result<(u64, u64), PluginError> {
        let mut sse = Sse::new(r);
        let mut out = Vec::new();
        if let Some(first) = first_chunk {
            sse.push(first, &mut out);
            if !out.is_empty() {
                host::body_write_chunk(writer, &out)?;
                out.clear();
            }
        }
        let mut buf = vec![0u8; CHUNK];
        while let Some(n) = host::body_read_chunk(upstream, &mut buf)? {
            sse.push(&buf[..n], &mut out);
            if !out.is_empty() {
                host::body_write_chunk(writer, &out)?;
                out.clear();
            }
        }
        sse.finish(&mut out);
        if !out.is_empty() {
            host::body_write_chunk(writer, &out)?;
        }
        Ok((sse.restored(), sse.miss()))
    }

    pub fn ui_describe(_: Value) -> Option<Value> {
        let cfg = current_settings();
        let history = load_history();
        result(Ok(describe_with_history(
            &cfg,
            known_users().len(),
            STATS.get(),
            &history,
        )))
    }

    pub fn ui_invoke_action(args: Value) -> Option<Value> {
        let (call, action) = action_call(&args);
        result((|| match action {
            "test_redact" => {
                let sample = call
                    .get("inputs")
                    .and_then(|v| v.get("sample_text"))
                    .or_else(|| call.get("sample_text"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if sample.trim().is_empty() {
                    return Err(PluginError::invalid_input("请输入需要测试的文本"));
                }
                let cfg = current_settings();
                let key = match load_key()? {
                    Some(k) => k,
                    None => crypto::derive_master("dry-run", sample.as_bytes()),
                };
                Ok(dry_run_text(sample, &key, &cfg, &known_users()))
            }
            "clear_history" | "clear_replacements" => {
                let _ = host::storage_delete(HISTORY_STORE);
                CACHED_HISTORY.with_borrow_mut(|slot| *slot = None);
                RECENT.with_borrow_mut(VecDeque::clear);
                STATS.set(RedactStats::new());
                Ok(json!({
                    "ok": true,
                    "message": "已清空最近脱敏替换记录。",
                }))
            }
            "clear_known_users" => {
                let _ = host::storage_delete(USERS_STORE);
                Ok(json!({
                    "ok": true,
                    "message": "已清除本地记录的用户名。",
                }))
            }
            other => Err(PluginError::unsupported(format!(
                "隐私脱敏插件不支持此操作 `{other}`"
            ))),
        })())
    }
}

#[cfg(target_arch = "wasm32")]
use wasm::{on_request, on_response, ui_describe, ui_invoke_action};

#[cfg(not(target_arch = "wasm32"))]
fn on_request(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn on_response(_: Value) -> Option<Value> {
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
mod tests;
