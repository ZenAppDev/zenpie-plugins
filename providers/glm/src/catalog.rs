//! GLM 模型目录元数据与上游 `/models` 合并（参考 `yetone/magpie` `zhipu_plan_catalog.json`
//! 与 `magpie-community/plugins/packages/zcode/index.mjs`）。

use serde_json::{Map, Value, json};
use zenpie_plugins_kit::{extract_model_protocols_and_apis, is_passthrough_protocol};

use crate::{PlanKind, ProviderSpec};

struct KnownModel {
    id: &'static str,
    display_name: &'static str,
    context: u64,
    output: u64,
    reasoning: bool,
    attachment: bool,
    coding_only: bool,
    efforts: &'static [&'static str],
}

const KNOWN_MODELS: &[KnownModel] = &[
    KnownModel {
        id: "glm-5.4",
        display_name: "GLM-5.4",
        context: 1_000_000,
        output: 131_072,
        reasoning: true,
        attachment: true,
        coding_only: true,
        efforts: &["low", "high", "max"],
    },
    KnownModel {
        id: "glm-5.3",
        display_name: "GLM-5.3",
        context: 1_000_000,
        output: 131_072,
        reasoning: true,
        attachment: false,
        coding_only: false,
        efforts: &["low", "high", "max"],
    },
    KnownModel {
        id: "glm-5.3-flash",
        display_name: "GLM-5.3-Flash",
        context: 1_000_000,
        output: 131_072,
        reasoning: true,
        attachment: true,
        coding_only: false,
        efforts: &["low", "high", "max"],
    },
    KnownModel {
        id: "glm-5.2",
        display_name: "GLM-5.2",
        context: 1_000_000,
        output: 128_000,
        reasoning: true,
        attachment: false,
        coding_only: false,
        efforts: &["none", "high", "max"],
    },
    KnownModel {
        id: "glm-5.1",
        display_name: "GLM-5.1",
        context: 1_000_000,
        output: 128_000,
        reasoning: true,
        attachment: false,
        coding_only: false,
        efforts: &["none", "high", "max"],
    },
    KnownModel {
        id: "glm-5",
        display_name: "GLM-5",
        context: 202_752,
        output: 131_072,
        reasoning: true,
        attachment: false,
        coding_only: false,
        efforts: &["none", "high"],
    },
    KnownModel {
        id: "glm-5-turbo",
        display_name: "GLM-5-Turbo",
        context: 202_752,
        output: 131_072,
        reasoning: true,
        attachment: false,
        coding_only: false,
        efforts: &["none", "high"],
    },
    KnownModel {
        id: "glm-4.7",
        display_name: "GLM-4.7",
        context: 200_000,
        output: 128_000,
        reasoning: true,
        attachment: false,
        coding_only: false,
        efforts: &["none", "high"],
    },
    KnownModel {
        id: "glm-4.6",
        display_name: "GLM-4.6",
        context: 200_000,
        output: 128_000,
        reasoning: true,
        attachment: false,
        coding_only: false,
        efforts: &["none", "high"],
    },
    KnownModel {
        id: "glm-4.5",
        display_name: "GLM-4.5",
        context: 128_000,
        output: 96_000,
        reasoning: true,
        attachment: false,
        coding_only: false,
        efforts: &["none", "high"],
    },
    KnownModel {
        id: "glm-4.5-air",
        display_name: "GLM-4.5-Air",
        context: 128_000,
        output: 96_000,
        reasoning: true,
        attachment: false,
        coding_only: false,
        efforts: &["none", "high"],
    },
];

fn find_known(id: &str) -> Option<&'static KnownModel> {
    KNOWN_MODELS
        .iter()
        .find(|m| m.id.eq_ignore_ascii_case(id.trim()))
}

fn enrich_entry(spec: &ProviderSpec, mut base: Map<String, Value>) -> Value {
    let id = base
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let known = find_known(&id);
    if base
        .get("display_name")
        .and_then(Value::as_str)
        .is_none_or(|s| s.trim().is_empty())
    {
        let label = known.map_or(id.as_str(), |k| k.display_name);
        base.insert("display_name".into(), json!(label));
    }
    let (extracted_protos, extracted_apis) = extract_model_protocols_and_apis(&id, &base);
    let pure_passthrough =
        !extracted_protos.is_empty() && extracted_protos.iter().all(|p| is_passthrough_protocol(p));
    if pure_passthrough {
        base.insert("protocols".into(), json!(extracted_protos));
        if !base.get("supported_apis").is_some_and(Value::is_array) && !extracted_apis.is_empty() {
            base.insert("supported_apis".into(), json!(extracted_apis));
        }
        base.remove("reasoning_efforts");
        base.remove("default_reasoning_effort");
        return Value::Object(base);
    }

    let default_apis: &[&str] = if spec.plan == PlanKind::Coding {
        &["chat.completions", "responses", "messages"]
    } else {
        &["chat.completions", "messages"]
    };
    let mut supported_apis: Vec<String> = default_apis.iter().map(|s| (*s).to_string()).collect();
    for api in extracted_apis {
        if !supported_apis.iter().any(|x| x == &api) {
            supported_apis.push(api);
        }
    }
    let default_protos: &[&str] = if default_apis.contains(&"responses") {
        &["openai", "openai_responses", "anthropic"]
    } else {
        &["openai", "anthropic"]
    };
    let mut protocols: Vec<String> = default_protos.iter().map(|s| (*s).to_string()).collect();
    for proto in extracted_protos {
        if !protocols.iter().any(|x| x == &proto) {
            protocols.push(proto);
        }
    }
    let supports_responses = protocols.iter().any(|p| p == "openai_responses");
    base.insert("protocols".into(), json!(protocols));
    base.insert("supported_apis".into(), json!(supported_apis));
    let ws_protocols: Vec<&str> = if supports_responses {
        vec!["openai_responses"]
    } else {
        Vec::new()
    };
    base.entry("web_search".to_string()).or_insert_with(|| {
        json!({
            "protocols": ws_protocols,
            "with_function_tools": supports_responses,
            "quirks": [],
        })
    });
    if let Some(k) = known {
        base.entry("limit".to_string())
            .or_insert_with(|| json!({"context": k.context, "output": k.output}));
        base.entry("capabilities".to_string()).or_insert_with(|| {
            json!({
                "reasoning": k.reasoning,
                "tool_call": true,
                "attachment": k.attachment,
            })
        });
        if !k.efforts.is_empty() {
            base.entry("reasoning_efforts".to_string())
                .or_insert_with(|| json!(k.efforts));
        }
    }
    Value::Object(base)
}

/// 合并上游 `/models` 响应（OpenAI `{data: [...]}` 格式）与内置 GLM 模型能力表。
pub fn merge_upstream_models(spec: &ProviderSpec, body: &Value) -> Vec<Value> {
    let Some(items) = body.get("data").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(obj) = item.as_object() else {
            continue;
        };
        if obj
            .get("id")
            .and_then(Value::as_str)
            .is_none_or(|s| s.trim().is_empty())
        {
            continue;
        }
        out.push(enrich_entry(spec, obj.clone()));
    }
    out
}

/// 当上游 `/models` 端点不可用（如 404/405）时的内置 GLM 模型清单回退。
pub fn curated_models(spec: &ProviderSpec) -> Vec<Value> {
    KNOWN_MODELS
        .iter()
        .filter(|m| spec.plan == PlanKind::Coding || !m.coding_only)
        .map(|m| {
            let mut base = Map::new();
            base.insert("id".into(), json!(m.id));
            base.insert("object".into(), json!("model"));
            base.insert("owned_by".into(), json!(spec.site.as_str()));
            enrich_entry(spec, base)
        })
        .collect()
}
