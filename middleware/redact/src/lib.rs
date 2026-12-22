mod cache;
mod crypto;
mod dry_run;
mod history;
mod redact;
mod restore;
#[cfg(target_arch = "wasm32")]
mod wasm;

use std::collections::BTreeMap;

use serde_json::{Value, json};
use zenpie_plugins_kit::{b64_decode, b64_encode};

pub use cache::FieldCache;
pub use crypto::{Key, derive_master};
use dry_run::DEFAULT_DRY_RUN_SAMPLE;
pub use dry_run::dry_run_text;
pub use history::{
    MAX_HISTORY_ITEMS, MAX_RECORD_ORIGINAL_BYTES, ReplacementRecord, backfill_request_time,
    build_combined_restore_map, build_redact_summary, build_restore_event, decode_history,
    encode_history, extract_time_label, merge_history, parse_http_date_utc,
};
pub use redact::{
    Kind, MAX_PATTERN_CHARS, MAX_PATTERNS, PatternError, Protocol, Redacted, ReplacedItem,
    Settings, redact_body,
};
pub use restore::{Restore, Sse, restore_json, restore_json_with_counts};

pub const PLUGIN_ID: &str = "middleware-redact";

const META_LIMIT: usize = 60 * 1024;

pub fn request_meta(key: &Key, request_id: &str, r: &Redacted) -> (Value, bool) {
    let plain = serde_json::to_vec(&r.map).unwrap_or_default();
    let sealed = b64_encode(&crypto::seal(key, request_id, &plain));
    let counts_len = serde_json::to_vec(&r.counts).map_or(2, |b| b.len());
    const ENVELOPE_OVERHEAD: usize = r#"{"replaced":,"sealed":""}"#.len();
    if ENVELOPE_OVERHEAD + counts_len + sealed.len() <= META_LIMIT {
        (json!({"replaced": r.counts, "sealed": sealed}), true)
    } else {
        (json!({"replaced": r.counts}), false)
    }
}

pub fn open_meta(key: &Key, request_id: &str, meta: &Value) -> Option<BTreeMap<String, String>> {
    let sealed = b64_decode(meta["sealed"].as_str()?)?;
    serde_json::from_slice(&crypto::open(key, request_id, &sealed)?).ok()
}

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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RedactStats {
    pub requests_redacted: u64,
    pub values_replaced: u64,
    pub by_kind: [u64; Kind::ALL.len()],
}

impl RedactStats {
    pub const fn new() -> Self {
        Self {
            requests_redacted: 0,
            values_replaced: 0,
            by_kind: [0; Kind::ALL.len()],
        }
    }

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

pub fn describe(cfg: &Settings, known_users: usize) -> Value {
    describe_with_history(cfg, known_users, RedactStats::default(), &[])
}

pub fn describe_with_stats(cfg: &Settings, known_users: usize, stats: RedactStats) -> Value {
    describe_with_history(cfg, known_users, stats, &[])
}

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
