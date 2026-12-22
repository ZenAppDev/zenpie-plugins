use super::*;

const KEY: Key = [3; 32];

fn cfg(v: Value) -> Settings {
    Settings::parse(&v)
}

/// 对单个字符串做替换，返回 (结果, 映射)。
fn redact_str(
    s: &str,
    settings: &Settings,
    users: &[String],
) -> (String, BTreeMap<String, String>) {
    let mut r = Redactor {
        key: &KEY,
        cfg: settings,
        users,
        tokens: HashMap::new(),
        map: BTreeMap::new(),
        counts: BTreeMap::new(),
        items: Vec::new(),
        item_index: HashMap::new(),
        cache: None,
    };
    let mut s = s.to_string();
    r.redact(&mut s, false);
    (s, r.map)
}

fn kinds(s: &str) -> Vec<(String, Kind)> {
    let r = Redactor {
        key: &KEY,
        cfg: &cfg(json!({})),
        users: &[],
        tokens: HashMap::new(),
        map: BTreeMap::new(),
        counts: BTreeMap::new(),
        items: Vec::new(),
        item_index: HashMap::new(),
        cache: None,
    };
    r.hits(s, false)
        .into_iter()
        .map(|h| (s[h.start..h.end].to_string(), h.kind))
        .collect()
}

/// 编造的测试密钥：前缀加上按固定规律排出的字符（源码里不写完整的密钥样式字符串）。
fn made_up(prefix: &str, n: usize, alphabet: &str) -> String {
    let a = alphabet.as_bytes();
    let tail: String = (0..n).map(|i| a[(i * 7 + 3) % a.len()] as char).collect();
    format!("{prefix}{tail}")
}

const MIXED: &str = "q7Wm2Zr9Lk4Xv8Pn3Jt6Hb5Fd1Gs0Yc";
const UPPER: &str = "Q7WM2ZR9LK4XV8PN3JT6HB5FD1GS0YC";

#[test]
fn detects_provider_keys_and_tokens() {
    let cases = [
        made_up("sk-proj-", 24, MIXED),
        made_up("sk-ant-api03-", 30, MIXED),
        made_up("ghp_", 36, MIXED),
        made_up("github_pat_11", 30, MIXED),
        made_up("AKIA", 16, UPPER),
        made_up("AIza", 35, MIXED),
        made_up("xoxb-", 20, MIXED),
        format!(
            "eyJ{}.eyJ{}.{}",
            made_up("", 16, MIXED),
            made_up("", 20, MIXED),
            made_up("", 24, MIXED)
        ),
    ];
    for c in cases {
        assert_eq!(
            kinds(&format!("key: {c}.")),
            [(c.clone(), Kind::Secret)],
            "{c}"
        );
    }
    // Bearer 只换令牌；AWS secret 只换值
    let token = made_up("", 24, MIXED);
    assert_eq!(
        kinds(&format!("Authorization: Bearer {token}")),
        [(token, Kind::Secret)]
    );
    let aws = made_up("", 40, MIXED);
    assert_eq!(
        kinds(&format!("aws_secret_access_key = \"{aws}\"")),
        [(aws, Kind::Secret)]
    );
    // 普通词、太短的、嵌在别的词里的不算
    let embedded = made_up("mask-", 24, MIXED);
    for s in [
        "pip install sk-learn",
        embedded.as_str(),
        "Bearer $TOKEN",
        "AKIA123",
    ] {
        assert!(kinds(s).is_empty(), "{s}");
    }
}

#[test]
fn detects_ips_but_not_loopback() {
    assert_eq!(
        kinds("ssh 10.20.30.40 then curl http://203.0.113.9:8080/x and [fe80::1c2b:3a4d]:22"),
        [
            ("10.20.30.40".to_string(), Kind::Ip),
            ("203.0.113.9".to_string(), Kind::Ip),
            ("fe80::1c2b:3a4d".to_string(), Kind::Ip),
        ]
    );
    assert_eq!(
        kinds("2001:db8:85a3::8a2e:370:7334."),
        [("2001:db8:85a3::8a2e:370:7334".to_string(), Kind::Ip)]
    );
    for s in [
        "127.0.0.1",
        "listen 0.0.0.0:80",
        "::1",
        "::ffff:127.0.0.1",
        "version 1.2.3.4.5",
        "at 12:30:45",
        "std::fmt",
        "999.1.1.1",
    ] {
        assert!(kinds(s).is_empty(), "{s}");
    }
}

#[test]
fn finds_usernames_in_home_paths() {
    let names = |s: &str| -> Vec<String> {
        home_user_spans(s)
            .into_iter()
            .map(|(a, b)| s[a..b].to_string())
            .collect()
    };
    assert_eq!(names("cd /Users/zorblax/code"), ["zorblax"]);
    assert_eq!(names("/home/quellyn."), ["quellyn"]);
    assert_eq!(names(r"C:\Users\Vantrel\AppData"), ["Vantrel"]);
    assert_eq!(names(r#"{"p":"C:\\Users\\vantrel\\x"}"#), ["vantrel"]);
    assert_eq!(names("/mnt/c/Users/vantrel/x"), ["vantrel"]);
    assert_eq!(names("file:///Users/zorblax/a.txt"), ["zorblax"]);
    for s in [
        "src/home/index.ts",
        "~/home/project",
        "/Users/Shared/x",
        "/home/",
    ] {
        assert!(names(s).is_empty(), "{s}");
    }
}

#[test]
fn replaces_username_everywhere_once_known() {
    let users = vec!["zorblax".to_string(), "qa".to_string()];
    let s = "drwxr-xr-x  5 zorblax  staff  160 /Users/zorblax/p /Users/qa/x qa zorblaxy";
    let (out, map) = redact_str(s, &cfg(json!({})), &users);
    let fake = crypto::fake_word(&KEY, "zorblax");
    let fake_qa = crypto::fake_word(&KEY, "qa");
    assert_eq!(
        out,
        format!("drwxr-xr-x  5 {fake}  staff  160 /Users/{fake}/p /Users/{fake_qa}/x qa zorblaxy")
    );
    assert_eq!(map[&fake], "zorblax");
}

#[test]
fn custom_words_and_hostnames_match_whole_words() {
    let settings =
        cfg(json!({"custom_words": ["Nebulon"], "hostnames": ["build-07.corp.example"]}));
    let (out, _) = redact_str(
        "Nebulon NebulonX ssh build-07.corp.example build-07.corp.example-2",
        &settings,
        &[],
    );
    let w = crypto::fake_word(&KEY, "Nebulon");
    let h = crypto::placeholder(&KEY, "HOSTNAME", "build-07.corp.example");
    assert_eq!(out, format!("{w} NebulonX ssh {h} build-07.corp.example-2"));
}

/// 只看某一类的命中。
fn only(s: &str, kind: Kind) -> Vec<String> {
    kinds(s)
        .into_iter()
        .filter(|(_, k)| *k == kind)
        .map(|(t, _)| t)
        .collect()
}

#[test]
fn detects_emails() {
    let cases = [
        (
            "contact: qa.tester+demo@mail.example.org.",
            "qa.tester+demo@mail.example.org",
        ),
        (
            "Author: Zorb Lax <zorb.lax@corp-mail.example.net>",
            "zorb.lax@corp-mail.example.net",
        ),
        (
            "Co-authored-by: bot <12345678+bot@users.noreply.github.com>",
            "12345678+bot@users.noreply.github.com",
        ),
        (
            r#"{"body":"hi\nlead@team.example.io"}"#,
            "lead@team.example.io",
        ),
        (
            "mailto:Ops-Team@Example.COM?subject=x",
            "Ops-Team@Example.COM",
        ),
    ];
    for (s, want) in cases {
        assert_eq!(only(s, Kind::Email), [want], "{s}");
    }
    for s in [
        "icon@2x.png",
        "git clone git@github.com:org/repo.git",
        "npm i left-pad@1.3.0",
        "import x from '@scope/pkg'",
        "ssh admin@localhost",
        "@app.route('/x')",
        "a@b",
        "user@-bad.example.com",
    ] {
        assert!(only(s, Kind::Email).is_empty(), "{s}");
    }
}

#[test]
fn detects_phone_numbers() {
    let cases = [
        ("call 13812345678 now", "13812345678"),
        ("+86 138 1234 5678", "+86 138 1234 5678"),
        ("86-139-8765-4321.", "86-139-8765-4321"),
        ("tel:+8615012345678", "+8615012345678"),
        ("电话：13987654321。", "13987654321"),
        ("US +1 415 555 0123, ok", "+1 415 555 0123"),
        ("UK +44 20 7946 0958", "+44 20 7946 0958"),
        ("+1 (415) 555-0123", "+1 (415) 555-0123"),
    ];
    for (s, want) in cases {
        assert_eq!(only(s, Kind::Phone), [want], "{s}");
    }
    for s in [
        "ts=1712345678901",
        "order 13812345678901",
        "v1.13812345678",
        "13812345678.5",
        "id a13812345678",
        "sha 9f13812345678ab",
        "12812345678",
        "1381234567",
        "/orders/13812345678",
        "build-13812345678",
        "2024-05-06 13:45:12 +0800",
        "+12345",
        "uuid 550e8400-e29b-41d4-a716-446655440000",
        "+1 (415 555 0123",
    ] {
        assert!(only(s, Kind::Phone).is_empty(), "{s}");
    }
}

#[test]
fn detects_id_card_numbers() {
    for id in [
        "110105199003071239",
        "440306198512312343",
        "330102200002294569",
        "45010319920614005X",
        "45010319920614005x",
    ] {
        assert_eq!(only(&format!("身份证：{id}。"), Kind::IdCard), [id], "{id}");
    }
    assert_eq!(
        only(r#"{"note":"id\n110105199003071239"}"#, Kind::IdCard),
        ["110105199003071239"]
    );
    for s in [
        "110105199003071230",  // 校验位不对
        "110105199013071232",  // 13 月
        "110105199002301231",  // 2 月 30 日
        "110105190002291239",  // 1900 年不是闰年
        "1110105199003071239", // 嵌在更长数字串里
        "1101051990030712390",
        "a110105199003071239",
        "110105199003071239b",
        "11010519900307123", // 17 位
    ] {
        assert!(only(s, Kind::IdCard).is_empty(), "{s}");
        assert!(only(s, Kind::Phone).is_empty(), "{s}");
    }
}

#[test]
fn detects_mac_addresses() {
    let cases = [
        ("ether 3c:22:fb:1a:2b:3c txqueuelen", "3c:22:fb:1a:2b:3c"),
        ("Physical Address: 3C-22-FB-1A-2B-3D", "3C-22-FB-1A-2B-3D"),
        ("HWaddr 02:42:ac:11:00:02.", "02:42:ac:11:00:02"),
    ];
    for (s, want) in cases {
        assert_eq!(only(s, Kind::Mac), [want], "{s}");
    }
    for s in [
        "00:00:00:00:00:00",
        "FF:FF:FF:FF:FF:FF",
        "at 12:34:56",
        "fe80::1c2b:3a4d",
        "fe:80:00:00:00:00:00:01",
        "aa:bb:cc:dd:ee:ff:00",
        "3c:22:fb:1a:2b",
        "3c:22-fb:1a:2b:3c",
        "550e8400-e29b-41d4-a716-446655440000",
        "sha 3c22fb1a2b3c4d5e",
        "x3c:22:fb:1a:2b:3c",
    ] {
        assert!(only(s, Kind::Mac).is_empty(), "{s}");
    }
}

#[test]
fn git_log_and_ifconfig_lines_only_lose_personal_values() {
    let s = "commit 9f8e7d6c\nAuthor: Zorb Lax <zorb.lax@corp-mail.example.net>\nDate:   Mon May 6 12:34:56 2024 +0800\n\nether 3c:22:fb:1a:2b:3c call 13812345678";
    let got: Vec<Kind> = kinds(s).into_iter().map(|(_, k)| k).collect();
    assert_eq!(got, [Kind::Email, Kind::Mac, Kind::Phone]);
    let (out, map) = redact_str(s, &cfg(json!({})), &[]);
    assert!(
        out.contains("<{{EMAIL_") && out.contains("ether {{MAC_") && out.contains("call {{PHONE_")
    );
    assert!(out.contains("12:34:56 2024 +0800"));
    assert_eq!(map.len(), 3);
}

#[test]
fn custom_patterns_replace_first_group_or_whole_match() {
    let settings = cfg(json!({"custom_patterns": [r"password=(\S+)", r"ACME-\d{4}"]}));
    let (out, map) = redact_str("password=Hunter2x! ticket ACME-1234 ok", &settings, &[]);
    let pw = crypto::placeholder(&KEY, "CUSTOM", "Hunter2x!");
    let ticket = crypto::placeholder(&KEY, "CUSTOM", "ACME-1234");
    assert_eq!(out, format!("password={pw} ticket {ticket} ok"));
    assert_eq!(map[&pw], "Hunter2x!");
}

#[test]
fn custom_patterns_skip_short_matches() {
    let settings = cfg(json!({"custom_patterns": [r"id=(\w+)", r"[a-z]{2}\d"]}));
    let (out, _) = redact_str("id=ab id=abc ok", &settings, &[]);
    let p = crypto::placeholder(&KEY, "CUSTOM", "abc");
    assert_eq!(out, format!("id=ab id={p} ok"));
    // 不足 3 个字符的匹配不换，多字节字符按字符数算
    let settings = cfg(json!({"custom_patterns": ["码.", "x"]}));
    assert_eq!(redact_str("密码是 x", &settings, &[]).0, "密码是 x");
}

#[test]
fn invalid_patterns_are_reported_by_index_without_source() {
    let bad = cfg(json!({"custom_patterns": ["ok\\d+", "secret-(\\w+"]}));
    let e = bad.pattern_error().unwrap();
    assert_eq!(e.index, 2);
    assert_eq!(e.reason, "语法错误");
    assert!(!e.to_string().contains("secret-"), "{e}");
    // 编译后过大的正则按无效处理（原文不到 512 个字符）
    let big = cfg(json!({"custom_patterns": [r"\w{200}"]}));
    let e = big.pattern_error().unwrap();
    assert_eq!(
        (e.index, e.reason.as_str()),
        (1, "编译后超出 1024 KiB 大小上限")
    );
    assert!(
        cfg(json!({"custom_patterns": [r"\w{20}"]}))
            .pattern_error()
            .is_none()
    );
    // 关掉开关时不拒绝
    let off = cfg(json!({"types": {"custom_pattern": false}, "custom_patterns": ["("]}));
    assert!(off.pattern_error().is_none());
    // 条数、长度、类型
    let many: Vec<String> = (0..=MAX_PATTERNS).map(|i| format!("tag{i}")).collect();
    assert_eq!(
        cfg(json!({"custom_patterns": many}))
            .pattern_error()
            .unwrap()
            .index,
        33
    );
    let long = "a".repeat(MAX_PATTERN_CHARS + 1);
    let e = cfg(json!({"custom_patterns": [long]}))
        .pattern_error()
        .unwrap();
    assert_eq!((e.index, e.reason.as_str()), (1, "超过 512 个字符"));
    let e = cfg(json!({"custom_patterns": ["abc", 42]}))
        .pattern_error()
        .unwrap();
    assert_eq!((e.index, e.reason.as_str()), (2, "不是字符串"));
    assert!(
        cfg(json!({"custom_patterns": [r"(?i)acme-\d+"]}))
            .pattern_error()
            .is_none()
    );
}

#[test]
fn custom_patterns_never_nest_placeholders() {
    // 与内置规则重叠：完全重合时内置规则优先，只出一个占位符
    let key = made_up("sk-proj-", 24, MIXED);
    let settings = cfg(json!({"custom_patterns": [r"key=(\S+)", r"[a-z]+-[a-z]+-\w+"]}));
    let (out, map) = redact_str(&format!("key={key}"), &settings, &[]);
    assert_eq!(
        out,
        format!("key={}", crypto::placeholder(&KEY, "SECRET", &key))
    );
    assert_eq!(map.len(), 1);
    // 部分重叠：起点更早的自定义命中定类型，范围取并集，密钥不会漏出剩余部分
    let settings = cfg(json!({"custom_patterns": ["y=sk"]}));
    let (out, map) = redact_str(&format!("key={key}"), &settings, &[]);
    let union = format!("y={key}");
    assert_eq!(
        out,
        format!("ke{}", crypto::placeholder(&KEY, "CUSTOM", &union))
    );
    assert_eq!(map.values().collect::<Vec<_>>(), [&union]);
    // 文本里已有的占位符（模型改坏、没能还原的）不再被替换
    let settings = cfg(json!({"custom_patterns": [r"[a-z0-9_]{3,}", r"SECRET_\w+"]}));
    let (out, _) = redact_str("left {{SECRET_ab12cd34}} right", &settings, &[]);
    assert!(out.contains(" {{SECRET_ab12cd34}} "), "{out}");
    assert_eq!(out.matches("{{").count(), 3, "{out}");
}

#[test]
fn custom_patterns_skip_thinking_and_binary() {
    let raw = serde_json::to_vec(&json!({"messages": [{"role": "assistant", "content": [
        {"type": "thinking", "thinking": "ACME-1234", "signature": "c2ln"},
        {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "ACME-1234"}},
        {"type": "text", "text": "ACME-1234"}
    ]}]}))
    .unwrap();
    let settings = cfg(json!({"custom_patterns": [r"ACME-\d{4}"]}));
    let r = redact_body(
        Protocol::Anthropic,
        &raw,
        &KEY,
        &settings,
        &mut Vec::new(),
        &mut FieldCache::default(),
    )
    .unwrap();
    let v: Value = serde_json::from_slice(&r.body).unwrap();
    let c = &v["messages"][0]["content"];
    assert_eq!(c[0]["thinking"], "ACME-1234");
    assert_eq!(c[1]["source"]["data"], "ACME-1234");
    assert!(c[2]["text"].as_str().unwrap().starts_with("{{CUSTOM_"));
    assert_eq!(r.counts["custom_pattern"], 1);
}

#[test]
fn type_switches_turn_detectors_off() {
    let settings = cfg(json!({"types": {"ip": false}}));
    let (out, _) = redact_str("10.1.2.3 sk-proj-Qx7mVb2LkP9sRt4WnZc8Yd3F", &settings, &[]);
    assert!(out.starts_with("10.1.2.3 {{SECRET_"));
    let s = "a.b@mail.example.org 13812345678 3c:22:fb:1a:2b:3c 110105199003071239";
    let off =
        cfg(json!({"types": {"email": false, "phone": false, "mac": false, "idcard": false}}));
    assert_eq!(redact_str(s, &off, &[]).0, s);
    let (out, _) = redact_str(s, &cfg(json!({})), &[]);
    assert!(out.starts_with("{{EMAIL_") && out.contains(" {{PHONE_"));
    assert!(out.contains(" {{MAC_") && out.contains(" {{IDCARD_"));
}

fn body(proto: Protocol, v: Value) -> (Value, Redacted) {
    let raw = serde_json::to_vec(&v).unwrap();
    let mut users = Vec::new();
    let r = redact_body(
        proto,
        &raw,
        &KEY,
        &cfg(json!({})),
        &mut users,
        &mut FieldCache::default(),
    )
    .unwrap();
    (serde_json::from_slice(&r.body).unwrap(), r)
}

#[test]
fn anthropic_body_keeps_thinking_and_model_and_appends_note() {
    let (v, r) = body(
        Protocol::Anthropic,
        json!({
            "model": "claude-test",
            "system": [{"type": "text", "text": "cwd /Users/zorblax/app"}],
            "messages": [
                {"role": "user", "content": "token sk-proj-Qx7mVb2LkP9sRt4WnZc8Yd3F"},
                {"role": "assistant", "content": [
                    {"type": "thinking", "thinking": "/Users/zorblax", "signature": "c2ln"},
                    {"type": "tool_use", "id": "toolu_1", "name": "Read", "input": {"file_path": "/Users/zorblax/a"}}
                ]}
            ]
        }),
    );
    let fake = crypto::fake_word(&KEY, "zorblax");
    assert_eq!(v["model"], "claude-test");
    assert_eq!(v["system"][0]["text"], format!("cwd /Users/{fake}/app"));
    assert_eq!(v["system"][1]["text"], NOTE);
    assert_eq!(v["messages"][1]["content"][0]["thinking"], "/Users/zorblax");
    assert_eq!(
        v["messages"][1]["content"][1]["input"]["file_path"],
        format!("/Users/{fake}/a")
    );
    assert_eq!(r.counts["username"], 2);
    assert_eq!(r.counts["secret"], 1);
    assert_eq!(r.map.len(), 2);
}

#[test]
fn note_goes_to_each_protocols_system_slot() {
    let (v, _) = body(
        Protocol::OpenAi,
        json!({"model": "m", "messages": [{"role": "user", "content": "ip 10.9.8.7"}]}),
    );
    assert_eq!(v["messages"][0], json!({"role": "system", "content": NOTE}));
    let (v, _) = body(
        Protocol::OpenAi,
        json!({"model": "m", "messages": [{"role": "system", "content": "be brief"}, {"role": "user", "content": "ip 10.9.8.7"}]}),
    );
    assert_eq!(v["messages"][0]["content"], format!("be brief\n\n{NOTE}"));
    let (v, _) = body(
        Protocol::Gemini,
        json!({"contents": [{"role": "user", "parts": [{"text": "ip 10.9.8.7"}]}]}),
    );
    assert_eq!(v["systemInstruction"], json!({"parts": [{"text": NOTE}]}));
    let (v, _) = body(
        Protocol::Anthropic,
        json!({"system": "be brief", "messages": [{"role": "user", "content": "ip 10.9.8.7"}]}),
    );
    assert_eq!(v["system"], format!("be brief\n\n{NOTE}"));
    let (v, _) = body(
        Protocol::Responses,
        json!({"instructions": "be brief", "input": "ip 10.9.8.7"}),
    );
    assert_eq!(v["instructions"], format!("be brief\n\n{NOTE}"));
    let (v, _) = body(Protocol::Responses, json!({"input": "ip 10.9.8.7"}));
    assert_eq!(v["instructions"], NOTE);
}

#[test]
fn responses_body_rewrites_input_items_but_not_reasoning() {
    let secret = made_up("sk-proj-", 24, MIXED);
    let (v, r) = body(
        Protocol::Responses,
        json!({
            "model": "gpt-test",
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": format!("use {secret}")}]},
                {"type": "reasoning", "id": "rs_1", "summary": [{"type": "summary_text", "text": "ip 10.1.2.3"}], "encrypted_content": "gAAA 10.1.2.3"},
                {"type": "function_call", "call_id": "call_1", "name": "ssh", "arguments": "{\"host\":\"10.1.2.3\"}"},
                {"type": "function_call_output", "call_id": "call_1", "output": "connected to 10.1.2.3"}
            ]
        }),
    );
    let ip = r.map.iter().find(|(_, o)| *o == "10.1.2.3").unwrap().0;
    let items = &v["input"];
    assert_eq!(v["model"], "gpt-test");
    assert!(
        !items[0]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains(&secret)
    );
    assert_eq!(items[1]["summary"][0]["text"], "ip 10.1.2.3");
    assert_eq!(items[1]["encrypted_content"], "gAAA 10.1.2.3");
    let args: Value = serde_json::from_str(items[2]["arguments"].as_str().unwrap()).unwrap();
    assert_eq!(&args["host"], ip);
    assert_eq!(items[3]["output"], format!("connected to {ip}"));
    assert_eq!(v["instructions"], NOTE);
    assert_eq!((r.counts["secret"], r.counts["ip"]), (1, 2));

    // input 也可以是一个字符串
    let (v, _) = body(Protocol::Responses, json!({"input": "ip 10.1.2.3"}));
    assert_eq!(v["input"], format!("ip {ip}"));
}

#[test]
fn field_cache_gives_same_result_and_resets_on_settings_change() {
    let filler = "lorem ipsum dolor sit amet ".repeat(12);
    let msg = |i: usize| json!({"role": "user", "content": format!("{filler} turn {i} host 10.0.{i}.9 /Users/zorblax/p{i} ACME-{i:04}")});
    let convo = |n: usize| {
        serde_json::to_vec(&json!({"model": "m", "messages": (0..n).map(msg).collect::<Vec<_>>()}))
            .unwrap()
    };
    let settings = cfg(json!({"custom_patterns": [r"ACME-\d{4}"]}));
    let run = |raw: &[u8], cache: &mut FieldCache, settings: &Settings| {
        let mut users = vec!["zorblax".to_string()];
        redact_body(Protocol::OpenAi, raw, &KEY, settings, &mut users, cache).unwrap()
    };
    let mut cache = FieldCache::default();
    run(&convo(5), &mut cache, &settings);
    assert_eq!(cache.len(), 5);
    // 第 2 轮多两条消息：旧字段命中缓存，结果与不用缓存时完全一致
    let warm = run(&convo(7), &mut cache, &settings);
    assert_eq!(cache.len(), 7);
    let cold = run(&convo(7), &mut FieldCache::default(), &settings);
    assert_eq!(warm.body, cold.body);
    assert_eq!(warm.map, cold.map);
    assert_eq!(warm.counts, cold.counts);
    assert_eq!(warm.counts["custom_pattern"], 7);
    // 设置一变整体失效
    let changed = cfg(json!({"custom_patterns": [r"ACME-\d{4}"], "custom_words": ["Nebulon"]}));
    run(&convo(2), &mut cache, &changed);
    assert_eq!(cache.len(), 2);
    // 已知用户名变了也失效
    let mut users = vec!["zorblax".to_string(), "quellyn".to_string()];
    redact_body(
        Protocol::OpenAi,
        &convo(1),
        &KEY,
        &changed,
        &mut users,
        &mut cache,
    )
    .unwrap();
    assert_eq!(cache.len(), 1);
}

#[test]
fn untouched_bodies_pass_through() {
    let raw = br#"{"model":"m","messages":[{"role":"user","content":"hello 127.0.0.1"}]}"#;
    assert!(
        redact_body(
            Protocol::OpenAi,
            raw,
            &KEY,
            &cfg(json!({})),
            &mut Vec::new(),
            &mut FieldCache::default()
        )
        .is_none()
    );
    assert!(
        redact_body(
            Protocol::OpenAi,
            b"not json",
            &KEY,
            &cfg(json!({})),
            &mut Vec::new(),
            &mut FieldCache::default()
        )
        .is_none()
    );
}

#[test]
fn learned_usernames_are_cached_and_capped() {
    let mut users: Vec<String> = (0..MAX_KNOWN_USERS)
        .map(|i| format!("olduser{i}"))
        .collect();
    let raw = br#"{"messages":[{"role":"user","content":"ls /home/quellyn"}]}"#;
    let r = redact_body(
        Protocol::OpenAi,
        raw,
        &KEY,
        &cfg(json!({})),
        &mut users,
        &mut FieldCache::default(),
    )
    .unwrap();
    assert_eq!(users.len(), MAX_KNOWN_USERS);
    assert_eq!(users.last().map(String::as_str), Some("quellyn"));
    assert!(!users.iter().any(|u| u == "olduser0"));
    assert_eq!(r.counts["username"], 1);
}

#[test]
fn protocol_by_path() {
    assert_eq!(Protocol::of("/v1/messages"), Some(Protocol::Anthropic));
    assert_eq!(Protocol::of("/v1/chat/completions"), Some(Protocol::OpenAi));
    assert_eq!(Protocol::of("/v1/responses"), Some(Protocol::Responses));
    assert_eq!(
        Protocol::of("/v1beta/models/gemini-x:streamGenerateContent?alt=sse"),
        Some(Protocol::Gemini)
    );
    assert_eq!(Protocol::of("/v1/models"), None);
}

#[test]
fn finds_windows_lowercase_git_bash_and_double_escaped_home_paths_and_records_path_context() {
    let names = |s: &str| -> Vec<String> {
        home_user_spans(s)
            .into_iter()
            .map(|(a, b)| s[a..b].to_string())
            .collect()
    };
    assert_eq!(names(r"c:\users\admin\project"), ["admin"]);
    assert_eq!(names("cd /c/Users/admin/project"), ["admin"]);
    assert_eq!(names("cd /c/users/admin/project"), ["admin"]);
    assert_eq!(names("/mnt/c/users/admin/project"), ["admin"]);
    assert_eq!(
        names(r#"{"cmd":"dir C:\\\\Users\\\\admin\\\\x"}"#),
        ["admin"]
    );
    // 普通 REST 路由 `/users/list` 不应误判为本机家目录用户名
    assert!(names("GET /users/list HTTP/1.1").is_empty());

    // 识别出 `admin` 后，请求中的 `user/admin` 既替换为假词，又在 items 里保留 `user/admin → user/<假词>` 展示上下文
    let raw = serde_json::to_vec(&json!({
        "model": "gpt-test",
        "messages": [
            {"role": "system", "content": r"cwd c:\users\admin\repo"},
            {"role": "user", "content": "请检查 user/admin 下的配置以及 admin 的权限"}
        ]
    }))
    .unwrap();
    let mut known = Vec::new();
    let r = redact_body(
        Protocol::OpenAi,
        &raw,
        &KEY,
        &cfg(json!({})),
        &mut known,
        &mut FieldCache::default(),
    )
    .unwrap();
    assert_eq!(known, ["admin"]);
    let fake = crypto::fake_word(&KEY, "admin");
    let user_item = r
        .items
        .iter()
        .find(|it| it.kind == "username" && it.original == "admin")
        .expect("username item");
    assert_eq!(user_item.replacement, fake);
    assert_eq!(user_item.count, 3);
    assert!(
        user_item.display_original.ends_with("admin")
            && user_item.display_original != "admin"
            && user_item.display_replacement.ends_with(&fake),
        "{user_item:?}"
    );

    // 单独以已知用户名命中 `user/admin` 时，直接提取 `user/admin → user/<fake>`
    let raw2 = serde_json::to_vec(&json!({
        "model": "gpt-test",
        "messages": [{"role": "user", "content": "查看 user/admin 目录"}]
    }))
    .unwrap();
    let r2 = redact_body(
        Protocol::OpenAi,
        &raw2,
        &KEY,
        &cfg(json!({})),
        &mut known,
        &mut FieldCache::default(),
    )
    .unwrap();
    assert_eq!(r2.items[0].display_original, "user/admin");
    assert_eq!(r2.items[0].display_replacement, format!("user/{fake}"));
}
