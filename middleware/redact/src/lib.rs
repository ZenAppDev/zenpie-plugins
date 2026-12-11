//! `middleware-redact`：推理请求脱敏中间件（`middleware` 多例槽位）。
//!
//! 请求发往上游前，把密钥、令牌、邮箱、电话、身份证号、主机名、IP、MAC 地址和自定义正则命中的值换成 `{{KIND_xxxxxxxx}}`
//! 占位符，把用户名和自定义词换成
//! 纯字母假词，并在系统提示末尾要求模型原样保留它们；响应回来时（非流式 JSON 与 SSE 流式）换回原文。
//!
//! - 占位符 = 插件密钥对原文做 HMAC-SHA256 后截断，同一原文在任何请求里都相同；密钥首次运行时生成并存进插件存储。
//! - 还原只用本次请求实际替换到的映射。映射用插件密钥经 AES-256-GCM-SIV 加密（request_id 作附加认证数据）
//!   后放进 `middleware_meta`，on-response 落在哪个实例都能解开；本机不持久化映射。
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
mod redact;
mod restore;

use std::collections::BTreeMap;

use serde_json::{Value, json};
use zenpie_plugins_kit::{b64_decode, b64_encode};

pub use cache::FieldCache;
pub use crypto::{Key, derive_master};
pub use redact::{
    Kind, MAX_PATTERN_CHARS, MAX_PATTERNS, PatternError, Protocol, Redacted, Settings, redact_body,
};
pub use restore::{Restore, Sse, restore_json};

/// 宿主以插件 id 为键合并 meta。
pub const PLUGIN_ID: &str = "middleware-redact";

/// 宿主单中间件 meta 上限 64 KiB，留出余量。
const META_LIMIT: usize = 60 * 1024;

/// on-request 的 meta：各类型替换次数，以及密封后的映射（超过上限时省略，第二项为 `false`）。
pub fn request_meta(key: &Key, request_id: &str, r: &Redacted) -> (Value, bool) {
    let plain = serde_json::to_vec(&r.map).unwrap_or_default();
    let sealed = b64_encode(&crypto::seal(key, request_id, &plain));
    let meta = json!({"replaced": r.counts, "sealed": sealed});
    if meta.to_string().len() <= META_LIMIT {
        (meta, true)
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

const DRY_RUN_PREVIEW_CHARS: usize = 120;
const DRY_RUN_NOTE: &str = "（本地模拟试跑，不计入路由真实流量处理次数）";
const DEFAULT_DRY_RUN_SAMPLE: &str = "Authorization: Bearer sk-demo1234567890abcdef1234567890\n联系邮箱 alice@example.com，手机 13800138000，内网 IP 192.168.1.25";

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

fn replacement_kind_label(placeholder: &str) -> &'static str {
    let inner = placeholder
        .strip_prefix("{{")
        .and_then(|s| s.strip_suffix("}}"));
    let Some(body) = inner else {
        return "自定义词/用户名";
    };
    let Some((prefix, _)) = body.split_once('_') else {
        return "自定义词/用户名";
    };
    match prefix {
        "SECRET" => "密钥",
        "EMAIL" => "邮箱",
        "PHONE" => "电话",
        "IDCARD" => "身份证号",
        "HOSTNAME" => "主机名",
        "IP" => "IP",
        "MAC" => "MAC",
        "CUSTOM" => "自定义正则",
        _ => "自定义词/用户名",
    }
}

fn build_replacements(map: &BTreeMap<String, String>) -> Vec<Value> {
    map.iter()
        .map(|(placeholder, original)| {
            json!({
                "placeholder": placeholder,
                "kind": replacement_kind_label(placeholder),
                "original": original,
            })
        })
        .collect()
}

fn preview_text(text: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut truncated = false;
    for (count, ch) in text.chars().enumerate() {
        if count >= max_chars {
            truncated = true;
            break;
        }
        out.push(if ch == '\n' || ch == '\r' { ' ' } else { ch });
    }
    if truncated {
        out.push('…');
    }
    out
}

/// 纯函数试运行：对用户输入的样本文本执行「脱敏 → 还原」往返，供 `test_redact` 动作返回。
pub fn dry_run_text(sample_text: &str, key: &Key, cfg: &Settings, known_users: &[String]) -> Value {
    if let Some(e) = cfg.pattern_error() {
        return json!({
            "ok": false,
            "error": format!("{e}"),
            "message": format!("自定义正则有误，无法试跑：{e}"),
        });
    }
    let req_body = serde_json::to_vec(&json!({
        "model": "dry-run",
        "messages": [{"role": "user", "content": sample_text}]
    }))
    .unwrap_or_default();
    let mut users = known_users.to_vec();
    let mut cache = FieldCache::default();
    let Some(redacted) = redact_body(
        Protocol::OpenAi,
        &req_body,
        key,
        cfg,
        &mut users,
        &mut cache,
    ) else {
        return json!({
            "ok": true,
            "message": format!("未命中任何脱敏规则，文本保持原样{DRY_RUN_NOTE}"),
            "original_text": sample_text,
            "redacted_text": sample_text,
            "restored_text": sample_text,
            "replaced_counts": {},
            "replacements": [],
            "placeholder_count": 0,
            "unrestored_count": 0,
        });
    };
    let redacted_json: Value = serde_json::from_slice(&redacted.body).unwrap_or(Value::Null);
    let redacted_text = redacted_json["messages"]
        .as_array()
        .and_then(|msgs| {
            msgs.iter()
                .rev()
                .find(|m| m.get("role").and_then(Value::as_str) == Some("user"))
        })
        .and_then(|m| m.get("content").and_then(Value::as_str))
        .unwrap_or(sample_text)
        .to_string();
    let restore = Restore::new(redacted.map.clone());
    let resp_body = serde_json::to_vec(&json!({
        "choices": [{"message": {"role": "assistant", "content": redacted_text}}]
    }))
    .unwrap_or_default();
    let mut miss = 0;
    let restored_raw = restore_json(&restore, &resp_body, &mut miss).unwrap_or(resp_body);
    let restored_json: Value = serde_json::from_slice(&restored_raw).unwrap_or(Value::Null);
    let restored_text = restored_json["choices"][0]["message"]["content"]
        .as_str()
        .unwrap_or(&redacted_text)
        .to_string();
    let total_hits: u64 = redacted.counts.values().copied().sum();
    let message = if total_hits == 0 {
        format!("未命中任何脱敏规则，文本保持原样{DRY_RUN_NOTE}")
    } else {
        let breakdown = redacted
            .counts
            .iter()
            .map(|(k, v)| format!("{} {v}", kind_label(k)))
            .collect::<Vec<_>>()
            .join("、");
        let restore_status = if miss == 0 && restored_text == sample_text {
            "还原校验通过"
        } else {
            "还原有差异"
        };
        let preview = preview_text(&redacted_text, DRY_RUN_PREVIEW_CHARS);
        format!(
            "命中 {total_hits} 处（{breakdown}），{restore_status}。脱敏预览：{preview}{DRY_RUN_NOTE}"
        )
    };
    let replacements = build_replacements(&redacted.map);
    json!({
        "ok": true,
        "message": message,
        "original_text": sample_text,
        "redacted_text": redacted_text,
        "restored_text": restored_text,
        "replaced_counts": redacted.counts,
        "replacements": replacements,
        "placeholder_count": redacted.map.len(),
        "unrestored_count": miss,
    })
}

/// 设置页（纯函数，兼容 1.0 `layout`/`nodes` 与 `zenpie-decl 1.1` `config_schema`/`actions`/`status`）。
pub fn describe(cfg: &Settings, known_users: usize) -> Value {
    describe_with_stats(cfg, known_users, RedactStats::default())
}

/// 带实时脱敏计数的声明式界面描述。
pub fn describe_with_stats(cfg: &Settings, known_users: usize, stats: RedactStats) -> Value {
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
            "已开启 {enabled_count} / {} 项脱敏 · {} 条自定义规则 · 已识别 {known_users} 个本机用户名",
            Kind::ALL.len(),
            cfg.patterns.len()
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
            {"type": "section", "title": "识别类型（默认全部开启，切换后下一个请求生效）", "children": [
                {"type": "form", "children": [
                    row("密钥与令牌", Kind::Secret, "sk-、sk-ant-、ghp_ / github_pat_、AWS、Bearer、JWT 等，换成 {{SECRET_xxxxxxxx}}"),
                    row("邮箱", Kind::Email, "常见邮箱格式，含 git 作者行与 noreply 地址，换成 {{EMAIL_xxxxxxxx}}"),
                    row("电话", Kind::Phone, "大陆手机号（可带 +86 / 86 前缀与空格、横线）和 + 国家码的国际号码，换成 {{PHONE_xxxxxxxx}}"),
                    row("身份证号", Kind::IdCard, "18 位大陆居民身份证号，出生日期与校验位都要合法，换成 {{IDCARD_xxxxxxxx}}"),
                    row("用户名", Kind::Username, "从家目录路径自动识别，同一请求里单独出现的也替换，换成纯字母假词"),
                    row("主机名", Kind::Hostname, "按 hostnames 列表整词匹配，换成 {{HOSTNAME_xxxxxxxx}}"),
                    row("IP 地址", Kind::Ip, "IPv4 / IPv6，内网和公网都算，回环地址与 0.0.0.0 不换，换成 {{IP_xxxxxxxx}}"),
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
                {"type": "key_value", "label": "替换与还原", "value": "请求发往模型前先替换敏感信息，收到回复后自动换回原文，AI 工具看到的是真实值"},
                {"type": "key_value", "label": "映射隔离", "value": "每次请求独立生成加密映射并随上下文传递，不写入磁盘"},
                {"type": "key_value", "label": "重复字段加速", "value": "重复出现的长文本复用上次替换结果，仅存内存（单实例上限 32 MB，修改设置即清空）"},
                {"type": "key_value", "label": "还原失败处理", "value": "模型改动了占位符或找不到原文时原样返回，日志仅记录次数"},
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
                "description": "在本地试跑当前脱敏与还原规则，不会向任何模型发送数据。",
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

    use zenpie_plugin::guest::host;
    use zenpie_plugin::{PluginError, result};
    use zenpie_plugins_kit::wasm::{load_json, save_json, settings};
    use zenpie_plugins_kit::{header, header_value, str_of, without_headers};

    use super::*;

    const KEY_STORE: &str = "hmac-key";
    const USERS_STORE: &str = "usernames.json";
    const CHUNK: usize = 16 * 1024;
    /// meta 放不下映射时退回实例内存，最多留最近这么多个请求。
    const RECENT_MAX: usize = 32;

    thread_local! {
        static KEY: Cell<Option<Key>> = const { Cell::new(None) };
        static RECENT: RefCell<VecDeque<(String, BTreeMap<String, String>)>> =
            const { RefCell::new(VecDeque::new()) };
        /// 按字段缓存的替换结果，只在本实例内存里。
        static CACHE: RefCell<FieldCache> = RefCell::new(FieldCache::default());
        static STATS: Cell<RedactStats> = const { Cell::new(RedactStats::new()) };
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
            if q.len() >= RECENT_MAX {
                q.pop_front();
            }
            q.push_back((request_id.to_string(), map));
        });
    }

    fn recall(request_id: &str) -> Option<BTreeMap<String, String>> {
        RECENT.with_borrow_mut(|q| {
            let i = q.iter().position(|(id, _)| id == request_id)?;
            q.remove(i).map(|(_, m)| m)
        })
    }

    fn known_users() -> Vec<String> {
        serde_json::from_value(load_json(USERS_STORE)).unwrap_or_default()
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
            let (Some(proto), Some(handle)) =
                (Protocol::of(str_of(req, "url")), req["body"].as_u64())
            else {
                return Ok(pass());
            };
            let request_id = str_of(ctx, "request_id");
            let cfg = Settings::parse(&settings("default"));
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
                save_json(USERS_STORE, &json!(users))?;
            }
            let Some(r) = out else {
                return Ok(pass());
            };
            let mut st = STATS.get();
            st.record(&r.counts);
            STATS.set(st);
            let (meta, sealed) = request_meta(&key, request_id, &r);
            if !sealed {
                remember(request_id, r.map);
            }
            let body = host::body_from_bytes(&r.body);
            Ok(json!({
                "req": {"method": req["method"], "url": req["url"], "body": body},
                "short-circuit": null,
                "meta": meta,
            }))
        })())
    }

    pub fn on_response(args: Value) -> Option<Value> {
        let (ctx, resp) = (&args["ctx"], &args["resp"]);
        let passthrough = || result(Ok(resp.clone()));
        let meta = &ctx["middleware_meta"][PLUGIN_ID];
        let status = resp["status"].as_u64().unwrap_or(0);
        if meta.is_null() || !(200..300).contains(&status) {
            return passthrough();
        }
        let request_id = str_of(ctx, "request_id");
        let map = load_key()
            .ok()
            .flatten()
            .and_then(|k| open_meta(&k, request_id, meta))
            .or_else(|| recall(request_id));
        let Some(map) = map else {
            host::log(
                3,
                &format!("request_id={request_id} 取不到本次请求的还原映射，响应原样透传"),
            );
            return passthrough();
        };
        let headers = &resp["headers"];
        let ctype = header_value(headers, "content-type")
            .unwrap_or_default()
            .to_ascii_lowercase();
        let encoded = header_value(headers, "content-encoding")
            .is_some_and(|e| !e.eq_ignore_ascii_case("identity"));
        let sse = ctype.contains("text/event-stream");
        if encoded || !(sse || ctype.contains("json")) {
            return passthrough();
        }

        let r = Restore::new(map);
        let upstream = resp["body"].as_u64().unwrap_or(0) as u32;
        let (reader, writer) = host::body_new_pipe();
        // 先交出响应头，之后边读边写；非流式 JSON 也走这里，读上游不占用中间件的调用时限
        host::early_return(&json!({"ok": {
            "status": status,
            "headers": without_headers(headers, &["content-length"]),
            "body": reader,
        }}));
        let outcome = if sse {
            pump_sse(&r, upstream, writer)
        } else {
            rewrite_json(&r, upstream, writer)
        };
        host::body_drop(upstream);
        match outcome {
            Ok(miss) => {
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

    fn pump_sse(r: &Restore, upstream: u32, writer: u32) -> Result<u64, PluginError> {
        let mut sse = Sse::new(r);
        let mut buf = vec![0u8; CHUNK];
        let mut out = Vec::new();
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
        Ok(sse.miss())
    }

    fn rewrite_json(r: &Restore, upstream: u32, writer: u32) -> Result<u64, PluginError> {
        let raw = host::body_read_all(upstream)?;
        let mut miss = 0;
        let out = restore_json(r, &raw, &mut miss).unwrap_or(raw);
        host::body_write_chunk(writer, &out)?;
        Ok(miss)
    }

    pub fn ui_describe(_: Value) -> Option<Value> {
        result(Ok(describe_with_stats(
            &Settings::parse(&settings("default")),
            known_users().len(),
            STATS.get(),
        )))
    }

    pub fn ui_invoke_action(args: Value) -> Option<Value> {
        let call = args.get("call").unwrap_or(&args);
        let action = str_of(call, "action");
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
                let cfg = Settings::parse(&settings("default"));
                let key = match load_key()? {
                    Some(k) => k,
                    None => crypto::derive_master("dry-run", sample.as_bytes()),
                };
                Ok(dry_run_text(sample, &key, &cfg, &known_users()))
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
mod tests {
    use super::*;

    const KEY: Key = [5; 32];

    fn redacted(n: usize) -> Redacted {
        Redacted {
            body: Vec::new(),
            map: (0..n)
                .map(|i| {
                    (
                        format!("{{{{IP_{i:08}}}}}"),
                        format!("10.0.{}.{}", i / 250, i % 250 + 1),
                    )
                })
                .collect(),
            counts: BTreeMap::from([("ip", n as u64)]),
        }
    }

    #[test]
    fn meta_carries_counts_and_sealed_map_bound_to_request() {
        let r = redacted(3);
        let (meta, sealed) = request_meta(&KEY, "req_x", &r);
        assert!(sealed);
        assert_eq!(meta["replaced"], json!({"ip": 3}));
        let text = meta.to_string();
        assert!(!text.contains("10.0.0.1") && !text.contains("{{IP_"));
        assert_eq!(open_meta(&KEY, "req_x", &meta), Some(r.map));
        assert_eq!(open_meta(&KEY, "req_y", &meta), None);
        assert_eq!(open_meta(&[6; 32], "req_x", &meta), None);
    }

    #[test]
    fn oversized_map_stays_out_of_meta() {
        let (meta, sealed) = request_meta(&KEY, "req_x", &redacted(3000));
        assert!(!sealed);
        assert_eq!(meta, json!({"replaced": {"ip": 3000}}));
    }

    const PROMPT: &str = "deploy with sk-proj-Qx7mVb2LkP9sRt4WnZc8Yd3F to 10.20.30.40, mail \
        ops.lead@corp-mail.example.net, call +86 138 1234 5678, id 110105199003071239, mac 3c:22:fb:1a:2b:3c";

    #[test]
    fn end_to_end_request_then_streamed_response() {
        let raw = json!({
            "model": "claude-test",
            "stream": true,
            "system": "cwd /Users/zorblax/app",
            "messages": [{"role": "user", "content": PROMPT}]
        })
        .to_string();
        let mut users = Vec::new();
        let r = redact_body(
            Protocol::Anthropic,
            raw.as_bytes(),
            &KEY,
            &Settings::parse(&json!({})),
            &mut users,
            &mut FieldCache::default(),
        )
        .unwrap();
        let sent = String::from_utf8(r.body.clone()).unwrap();
        for leaked in [
            "zorblax",
            "sk-proj-Qx7mVb2LkP9sRt4WnZc8Yd3F",
            "10.20.30.40",
            "ops.lead@corp-mail.example.net",
            "138 1234 5678",
            "110105199003071239",
            "3c:22:fb:1a:2b:3c",
        ] {
            assert!(!sent.contains(leaked), "{leaked}");
        }
        assert_eq!(users, ["zorblax"]);
        assert_eq!(
            r.counts,
            BTreeMap::from([
                ("email", 1),
                ("idcard", 1),
                ("ip", 1),
                ("mac", 1),
                ("phone", 1),
                ("secret", 1),
                ("username", 1)
            ])
        );

        // 模型把收到的占位符拆成碎片回显
        let v: Value = serde_json::from_slice(&r.body).unwrap();
        let echoed = v["messages"][0]["content"].as_str().unwrap().to_string();
        let (meta, _) = request_meta(&KEY, "req_e2e", &r);
        let table = Restore::new(open_meta(&KEY, "req_e2e", &meta).unwrap());
        let mut sse = Sse::new(&table);
        let mut out = Vec::new();
        for piece in echoed.as_bytes().chunks(3) {
            let ev = json!({"type": "content_block_delta", "index": 0,
                            "delta": {"type": "text_delta", "text": std::str::from_utf8(piece).unwrap()}});
            sse.push(
                format!("event: content_block_delta\ndata: {ev}\n\n").as_bytes(),
                &mut out,
            );
        }
        sse.push(
            b"event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            &mut out,
        );
        sse.finish(&mut out);
        let text: String = String::from_utf8(out)
            .unwrap()
            .lines()
            .filter_map(|l| l.strip_prefix("data: "))
            .filter_map(|d| serde_json::from_str::<Value>(d).ok())
            .filter_map(|v| v["delta"]["text"].as_str().map(str::to_string))
            .collect();
        assert_eq!(text, PROMPT);
        assert_eq!(sse.miss(), 0);
    }

    #[test]
    fn invalid_pattern_rejection_names_index_not_source() {
        let cfg = Settings::parse(&json!({"custom_patterns": ["fine-\\d+", "tok_(abc"]}));
        let (status, body) = reject_invalid_pattern(&cfg.pattern_error().unwrap());
        assert_eq!(status, 400);
        let msg = body["error"]["message"].as_str().unwrap();
        assert!(msg.contains("第 2 条无效：语法错误"), "{msg}");
        assert!(!body.to_string().contains("tok_"), "{body}");
    }

    #[test]
    fn describe_lists_switches_and_fixed_values() {
        let cfg = Settings::parse(&json!({"types": {"ip": false}, "custom_words": ["Nebulon"]}));
        let d = describe(&cfg, 2);
        let rows = d["nodes"][0]["children"][0]["children"].as_array().unwrap();
        assert_eq!(rows.len(), Kind::ALL.len());
        for row in rows {
            let ip = row["label"].as_str().unwrap().contains("types.ip）");
            assert_eq!(
                row["value"].as_str().unwrap().starts_with("关闭"),
                ip,
                "{row}"
            );
        }
        assert_eq!(d["nodes"][2]["children"][0]["rows"], json!([["Nebulon"]]));
        let cfg = Settings::parse(&json!({"custom_patterns": ["ok-\\d+", "("]}));
        let bad_desc = describe(&cfg, 0);
        let rows = &bad_desc["nodes"][3]["children"][0]["rows"];
        assert_eq!(rows[0], json!(["1", "ok-\\d+", "有效"]));
        assert_eq!(rows[1][2], "无效：语法错误");

        let ui: zenpie_decl::PluginUiDescribe =
            serde_json::from_value(bad_desc).expect("zenpie-decl 1.1 envelope");
        zenpie_decl::validate_config_schema(ui.config_schema.as_ref().expect("config_schema"))
            .expect("valid config_schema");
        zenpie_decl::validate_actions(&ui.actions).expect("valid actions");
        let status = ui.status.as_ref().expect("status");
        zenpie_decl::validate_status_view(status).expect("valid status");
        assert_eq!(status.tone, zenpie_decl::StatusTone::Error);
        assert!(!status.notices.is_empty());

        let flat_cfg = Settings::parse(&json!({
            "type_email": false,
            "custom_words": ["ProjectNebula"]
        }));
        assert!(!flat_cfg.on(Kind::Email));
        assert!(flat_cfg.on(Kind::Secret));
        let dry = dry_run_text(
            "Key sk-test1234567890abcdef123456 for ProjectNebula",
            &KEY,
            &flat_cfg,
            &[],
        );
        assert_eq!(dry["ok"], true);
        assert_eq!(
            dry["original_text"],
            "Key sk-test1234567890abcdef123456 for ProjectNebula"
        );
        assert_ne!(
            dry["redacted_text"],
            "Key sk-test1234567890abcdef123456 for ProjectNebula"
        );
        assert_eq!(
            dry["restored_text"],
            "Key sk-test1234567890abcdef123456 for ProjectNebula"
        );
        let reps = dry["replacements"].as_array().expect("replacements array");
        assert_eq!(reps.len(), 2);
        assert!(reps[0]["placeholder"].as_str().is_some());
        assert!(
            reps.iter().any(|item| item["kind"] == "密钥"
                && item["original"] == "sk-test1234567890abcdef123456")
        );
        assert!(
            reps.iter().any(
                |item| item["kind"] == "自定义词/用户名" && item["original"] == "ProjectNebula"
            )
        );
        let mut st = RedactStats::new();
        st.record(&BTreeMap::from([("secret", 2), ("ip", 1)]));
        assert_eq!(st.requests_redacted, 1);
        assert_eq!(st.values_replaced, 3);
        assert_eq!(st.kind_summary(), "密钥 2 · IP 1");
        let desc_with_stats = describe_with_stats(&flat_cfg, 0, st);
        assert_eq!(
            desc_with_stats["status"]["items"]
                .as_array()
                .and_then(|arr| arr.last())
                .and_then(|item| item["value"].as_str()),
            Some("密钥 2 · IP 1")
        );
        let msg = dry["message"].as_str().expect("dry_run message");
        assert!(msg.contains("命中 2 处"), "{msg}");
        assert!(msg.contains("密钥 1"), "{msg}");
        assert!(msg.contains("自定义词 1"), "{msg}");
        assert!(msg.contains("还原校验通过"), "{msg}");
        assert!(
            msg.contains("（本地模拟试跑，不计入路由真实流量处理次数）"),
            "{msg}"
        );
    }

    #[test]
    fn dry_run_message_covers_no_hit_and_long_preview_truncation() {
        let cfg = Settings::parse(&json!({}));
        let plain = "普通中文与英文文本，不包含任何敏感信息。";
        let no_hit = dry_run_text(plain, &KEY, &cfg, &[]);
        assert_eq!(no_hit["ok"], true);
        assert_eq!(no_hit["original_text"], plain);
        assert_eq!(no_hit["redacted_text"], plain);
        assert_eq!(no_hit["restored_text"], plain);
        assert_eq!(no_hit["replacements"], json!([]));
        assert_eq!(no_hit["placeholder_count"], 0);
        assert_eq!(no_hit["unrestored_count"], 0);
        assert_eq!(
            no_hit["message"],
            "未命中任何脱敏规则，文本保持原样（本地模拟试跑，不计入路由真实流量处理次数）"
        );

        let default_sample = dry_run_text(DEFAULT_DRY_RUN_SAMPLE, &KEY, &cfg, &[]);
        assert_eq!(default_sample["ok"], true);
        assert_eq!(default_sample["unrestored_count"], 0);
        assert!(
            default_sample["placeholder_count"].as_u64().unwrap_or(0) >= 4,
            "{default_sample}"
        );

        let long_sample = format!("联系 alice@corp.example 处理 {}", "长文本内容".repeat(40));
        let hit = dry_run_text(&long_sample, &KEY, &cfg, &[]);
        assert_eq!(hit["ok"], true);
        assert_eq!(hit["restored_text"], long_sample);
        let msg = hit["message"].as_str().expect("hit message");
        assert!(msg.contains("命中 1 处（邮箱 1）"), "{msg}");
        assert!(msg.contains("还原校验通过"), "{msg}");
        assert!(msg.contains("脱敏预览："), "{msg}");
        assert!(msg.contains('…'), "expected truncated preview: {msg}");
        assert!(
            msg.contains("（本地模拟试跑，不计入路由真实流量处理次数）"),
            "{msg}"
        );

        let bad_cfg = Settings::parse(&json!({"custom_patterns": ["("]}));
        let err = dry_run_text("hello", &KEY, &bad_cfg, &[]);
        assert_eq!(err["ok"], false);
        assert!(err["error"].as_str().is_some_and(|s| !s.is_empty()));
        let err_msg = err["message"].as_str().expect("error message");
        assert!(err_msg.contains("自定义正则有误，无法试跑："), "{err_msg}");
    }
}
