use super::*;
use crate::redact::ReplacedItem;

const KEY: Key = [5; 32];

fn redacted(n: usize) -> Redacted {
    let items: Vec<ReplacedItem> = (0..n)
        .map(|i| {
            let ph = format!("{{{{IP_{i:08}}}}}");
            let orig = format!("10.0.{}.{}", i / 250, i % 250 + 1);
            ReplacedItem {
                kind: "ip",
                original: orig.clone(),
                replacement: ph.clone(),
                display_original: orig,
                display_replacement: ph,
                count: 1,
            }
        })
        .collect();
    let map = items
        .iter()
        .map(|it| (it.replacement.clone(), it.original.clone()))
        .collect();
    Redacted {
        body: Vec::new(),
        map,
        counts: BTreeMap::from([("ip", n as u64)]),
        items,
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
fn describe_lists_switches_fixed_values_and_recent_replacements() {
    let cfg = Settings::parse(&json!({"types": {"ip": false}, "custom_words": ["Nebulon"]}));
    let d = describe(&cfg, 2);
    assert_eq!(d["nodes"][0]["title"], "最近脱敏替换明细");
    let rows = d["nodes"][1]["children"][0]["children"].as_array().unwrap();
    assert_eq!(rows.len(), Kind::ALL.len());
    for row in rows {
        let ip = row["label"].as_str().unwrap().contains("types.ip）");
        assert_eq!(
            row["value"].as_str().unwrap().starts_with("关闭"),
            ip,
            "{row}"
        );
    }
    assert_eq!(d["nodes"][3]["children"][0]["rows"], json!([["Nebulon"]]));
    let cfg = Settings::parse(&json!({"custom_patterns": ["ok-\\d+", "("]}));
    let bad_desc = describe(&cfg, 0);
    let rows = &bad_desc["nodes"][4]["children"][0]["rows"];
    assert_eq!(rows[0], json!(["1", "ok-\\d+", "有效"]));
    assert_eq!(rows[1][2], "无效：语法错误");

    let ui: zenpie_decl::PluginUiDescribe =
        serde_json::from_value(bad_desc).expect("zenpie-decl 1.1 envelope");
    for node in &ui.nodes {
        zenpie_decl::validate_tree(node).expect("valid decl node");
    }
    zenpie_decl::validate_config_schema(ui.config_schema.as_ref().expect("config_schema"))
        .expect("valid config_schema");
    zenpie_decl::validate_actions(&ui.actions).expect("valid actions");
    assert!(ui.actions.iter().any(|a| a.id == "clear_history"));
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
        reps.iter()
            .any(|item| item["kind"] == "密钥"
                && item["original"] == "sk-test1234567890abcdef123456")
    );
    assert!(
        reps.iter()
            .any(|item| item["kind"] == "自定义词" && item["original"] == "ProjectNebula")
    );
    let mut st = RedactStats::new();
    st.record(&BTreeMap::from([("secret", 2), ("ip", 1)]));
    assert_eq!(st.requests_redacted, 1);
    assert_eq!(st.values_replaced, 3);
    assert_eq!(st.kind_summary(), "密钥 2 · IP 1");
    let desc_with_stats = describe_with_stats(&flat_cfg, 0, st);
    assert!(
        desc_with_stats["status"]["items"]
            .as_array()
            .expect("status items")
            .iter()
            .any(|item| item["label"] == "各类命中统计" && item["value"] == "密钥 2 · IP 1")
    );
    let msg = dry["message"].as_str().expect("dry_run message");
    assert!(msg.contains("命中 2 处"), "{msg}");
    assert!(msg.contains("密钥 1"), "{msg}");
    assert!(msg.contains("自定义词 1"), "{msg}");
    assert!(msg.contains("还原校验通过"), "{msg}");
    assert!(
        msg.contains("（本地模拟测试，不计入真实流量处理次数）"),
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
    let no_hit_decl: zenpie_decl::DeclNode =
        serde_json::from_value(no_hit["decl"].clone()).expect("decl");
    zenpie_decl::validate_tree(&no_hit_decl).expect("valid no-hit decl");
    assert_eq!(
        no_hit["message"],
        "未命中任何脱敏规则，文本保持原样（本地模拟测试，不计入真实流量处理次数）"
    );

    let default_sample = dry_run_text(DEFAULT_DRY_RUN_SAMPLE, &KEY, &cfg, &[]);
    assert_eq!(default_sample["ok"], true);
    assert_eq!(default_sample["unrestored_count"], 0);
    let hit_decl: zenpie_decl::DeclNode =
        serde_json::from_value(default_sample["decl"].clone()).expect("decl");
    zenpie_decl::validate_tree(&hit_decl).expect("valid hit decl");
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
        msg.contains("（本地模拟测试，不计入真实流量处理次数）"),
        "{msg}"
    );

    let bad_cfg = Settings::parse(&json!({"custom_patterns": ["("]}));
    let err = dry_run_text("hello", &KEY, &bad_cfg, &[]);
    assert_eq!(err["ok"], false);
    assert!(err["error"].as_str().is_some_and(|s| !s.is_empty()));
    let err_msg = err["message"].as_str().expect("error message");
    assert!(err_msg.contains("自定义正则有误，无法测试："), "{err_msg}");
}

#[test]
fn history_encryption_merge_time_backfill_and_fallback_restore_work() {
    let items1 = vec![
        ReplacedItem {
            kind: "username",
            original: "admin".into(),
            replacement: "xadfas".into(),
            display_original: "admin".into(),
            display_replacement: "xadfas".into(),
            count: 1,
        },
        ReplacedItem {
            kind: "secret",
            original: "sk-proj-Qx7mVb2LkP9sRt4WnZc8Yd3F".into(),
            replacement: "{{SECRET_11223344}}".into(),
            display_original: "sk-proj-Qx7mVb2LkP9sRt4WnZc8Yd3F".into(),
            display_replacement: "{{SECRET_11223344}}".into(),
            count: 2,
        },
    ];
    let mut records = Vec::new();
    merge_history(&mut records, &items1, "req_1", "", None);
    assert_eq!(records.len(), 2);
    assert_eq!(records[0].last_seen, "刚刚");

    // 收到上游响应的 HTTP Date 头后回填时间
    let parsed_date = parse_http_date_utc("Mon, 14 Dec 2026 07:24:37 GMT").expect("http date");
    assert_eq!(parsed_date, "2026-12-14 07:24:37 UTC");
    assert!(backfill_request_time(&mut records, "req_1", &parsed_date));
    assert_eq!(records[0].last_seen, "2026-12-14 07:24:37 UTC");

    // 第二轮再次命中 `user/admin`，累计次数并将展示对升级为带路径上下文的 `user/admin → user/xadfas`
    let items2 = vec![ReplacedItem {
        kind: "username",
        original: "admin".into(),
        replacement: "xadfas".into(),
        display_original: "user/admin".into(),
        display_replacement: "user/xadfas".into(),
        count: 3,
    }];
    merge_history(
        &mut records,
        &items2,
        "req_2",
        "",
        Some("2026-12-14 07:25:00 UTC"),
    );
    assert_eq!(records.len(), 2);
    assert_eq!(records[0].count, 4);
    assert_eq!(records[0].format_pair(), "user/admin → user/xadfas");

    // 密封落盘的密文字节绝不包含任何明文用户名或密钥
    let sealed = encode_history(&KEY, &records);
    let raw_lossy = String::from_utf8_lossy(&sealed);
    assert!(!raw_lossy.contains("admin"));
    assert!(!raw_lossy.contains("sk-proj-"));
    assert_eq!(decode_history(&KEY, &sealed), records);
    assert!(decode_history(&[9; 32], &sealed).is_empty());

    // 当次请求 meta 为空时，仍能通过历史记录构造完整还原表
    let combined = build_combined_restore_map(&records, &[], "", None);
    assert_eq!(combined.get("xadfas").map(String::as_str), Some("admin"));
    assert_eq!(
        combined.get("{{SECRET_11223344}}").map(String::as_str),
        Some("sk-proj-Qx7mVb2LkP9sRt4WnZc8Yd3F")
    );

    // 校验 `describe_with_history` 中的「最近脱敏替换明细」表格结构
    let cfg = Settings::parse(&json!({}));
    let desc = describe_with_history(&cfg, 1, RedactStats::default(), &records);
    let sec = &desc["nodes"][0];
    assert_eq!(sec["title"], "最近脱敏替换明细");
    let tbl = &sec["children"][0];
    assert_eq!(
        tbl["columns"],
        json!(["类别", "原始内容 → 脱敏替换值", "次数", "最近时间"])
    );
    assert_eq!(
        tbl["rows"][0],
        json!([
            "用户名",
            "user/admin → user/xadfas",
            "4",
            "2026-12-14 07:25:00 UTC"
        ])
    );

    // 校验日志与事件摘要不泄露任何敏感原文
    let fake_redacted = Redacted {
        body: Vec::new(),
        map: combined,
        counts: BTreeMap::from([("username", 3), ("secret", 2)]),
        items: vec![items2[0].clone(), items1[1].clone()],
    };
    let (log_msg, ev) = history::build_redact_summary("req_2", &fake_redacted);
    assert!(!log_msg.contains("admin") && !log_msg.contains("sk-proj-"));
    let ev_str = ev.to_string();
    assert!(!ev_str.contains("admin") && !ev_str.contains("sk-proj-"));
}
