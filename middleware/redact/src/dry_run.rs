//! 脱敏往返本地试跑（`test_redact` 动作）及通用 `zenpie_decl::DeclNode` 结果树构造。

use std::collections::BTreeMap;

use serde_json::{Value, json};
use zenpie_decl::DeclNode;

use crate::{FieldCache, Key, Protocol, Restore, Settings, kind_label, redact_body, restore_json};

const DRY_RUN_PREVIEW_CHARS: usize = 120;
const DRY_RUN_NOTE: &str = "（本地模拟试跑，不计入路由真实流量处理次数）";
pub(crate) const DEFAULT_DRY_RUN_SAMPLE: &str = "Authorization: Bearer sk-demo1234567890abcdef1234567890\n联系邮箱 alice@example.com，手机 13800138000，内网 IP 192.168.1.25";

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

fn build_dry_run_decl(
    original_text: &str,
    redacted_text: &str,
    restored_text: &str,
    replacements: &[Value],
) -> DeclNode {
    let mut children = vec![
        DeclNode::KeyValue {
            label: "原文".into(),
            value: original_text.to_string(),
        },
        DeclNode::KeyValue {
            label: "脱敏后（发往模型）".into(),
            value: redacted_text.to_string(),
        },
        DeclNode::KeyValue {
            label: "还原后（返回 Agent）".into(),
            value: restored_text.to_string(),
        },
    ];
    if replacements.is_empty() {
        children.push(DeclNode::KeyValue {
            label: "替换明细".into(),
            value: "未命中敏感信息".into(),
        });
    } else {
        let rows = replacements
            .iter()
            .map(|r| {
                vec![
                    r["kind"].as_str().unwrap_or_default().to_string(),
                    r["original"].as_str().unwrap_or_default().to_string(),
                    r["placeholder"].as_str().unwrap_or_default().to_string(),
                ]
            })
            .collect();
        children.push(DeclNode::Table {
            columns: vec!["类型".into(), "原文".into(), "占位符".into()],
            rows,
        });
    }
    DeclNode::Section {
        title: "脱敏试跑结果".into(),
        children,
    }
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
        let decl = build_dry_run_decl(sample_text, sample_text, sample_text, &[]);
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
            "decl": decl,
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
    let decl = build_dry_run_decl(sample_text, &redacted_text, &restored_text, &replacements);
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
        "decl": decl,
    })
}
