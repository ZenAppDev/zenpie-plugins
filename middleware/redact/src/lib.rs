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
use zenpie_plugin::{PluginError, result};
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

/// 设置页（纯函数，可单测）。
pub fn describe(cfg: &Settings, known_users: usize) -> Value {
    let row = |label: &str, k: Kind, how: &str| {
        json!({"type": "key_value",
               "label": format!("{label}（types.{}）", k.key()),
               "value": format!("{}：{how}", if cfg.on(k) { "开启" } else { "关闭" })})
    };
    let list =
        |items: &[String]| -> Vec<Vec<String>> { items.iter().map(|s| vec![s.clone()]).collect() };
    let patterns: Vec<Vec<String>> = cfg
        .patterns
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let state = match &p.compiled {
                Ok(_) => "有效".to_string(),
                Err(e) => format!("无效：{e}"),
            };
            let source = p.source.clone().unwrap_or_else(|| "（不是字符串）".into());
            vec![(i + 1).to_string(), source, state]
        })
        .collect();
    json!({"layout": "form_settings", "nodes": [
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
            {"type": "key_value", "label": "替换与还原", "value": "请求发往上游前替换，响应回来时换回原文，Agent 看到的是真实值"},
            {"type": "key_value", "label": "映射", "value": "只用本次请求建立的映射，加密后随请求上下文传递，不落盘"},
            {"type": "key_value", "label": "字段缓存", "value": "重复出现的长文字字段复用上次的替换结果，只存在实例内存（每个实例最多 32 MB，设置一变就清空）"},
            {"type": "key_value", "label": "还原失败", "value": "模型改动了占位符或找不到原文时原样透传，日志里只记次数"},
            {"type": "key_value", "label": "已识别的用户名", "value": format!("{known_users} 个（只存在本机插件存储）")},
            {"type": "key_value", "label": "推荐管线设置", "value": "surfaces = [\"inference\"]，on_error = \"fail_closed\""}
        ]}
    ]})
}

zenpie_plugin::abi_section!("middleware-plugin");
zenpie_plugin::export!("middleware", "on-request", on_request);
zenpie_plugin::export!("middleware", "on-response", on_response);
zenpie_plugin::export!("ui-decl", "describe", ui_describe);
zenpie_plugin::export!("ui-decl", "render-view", ui_describe);
zenpie_plugin::export!("ui-decl", "invoke-action", unsupported);

fn unsupported(_: Value) -> Option<Value> {
    result(Err(PluginError::unsupported(
        "middleware-redact 没有界面动作，请修改模块 default 的设置",
    )))
}

#[cfg(target_arch = "wasm32")]
mod wasm {
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;

    use zenpie_plugin::guest::host;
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
        result(Ok(describe(
            &Settings::parse(&settings("default")),
            known_users().len(),
        )))
    }
}

#[cfg(target_arch = "wasm32")]
use wasm::{on_request, on_response, ui_describe};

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
        let rows = &describe(&cfg, 0)["nodes"][3]["children"][0]["rows"];
        assert_eq!(rows[0], json!(["1", "ok-\\d+", "有效"]));
        assert_eq!(rows[1][2], "无效：语法错误");
    }
}
