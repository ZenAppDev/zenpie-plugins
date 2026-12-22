use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::{ActiveItem, StreamEncoder};
use crate::ir::{
    CanonicalUsage, LineCiter, decode_responses_tools_map, encode_responses_tools_map,
};

impl StreamEncoder {
    #[inline(never)]
    pub(crate) fn snapshot(&self) -> Value {
        let active = match &self.active {
            Some(ActiveItem::Thinking {
                output_index,
                item_id,
                text,
                encrypted_content,
            }) => {
                json!({"kind": "th", "oi": output_index, "id": item_id, "text": text, "enc": encrypted_content})
            }
            Some(ActiveItem::Message {
                output_index,
                item_id,
                text,
                annotations,
            }) => {
                json!({"kind": "msg", "oi": output_index, "id": item_id, "text": text, "anns": annotations})
            }
            Some(ActiveItem::ToolCall { .. }) | None => Value::Null,
        };
        let mut snap = json!({
            "id": self.id,
            "model": self.model,
            "seq": self.seq,
            "created": self.created,
            "finished": self.finished,
            "next_oi": self.next_output_index,
            "active": active,
            "pending_anth_sig": self.pending_anth_sig,
            "completed": self.completed_output,
            "all_text": self.all_text,
            "had_tool": self.had_tool,
            "citer": self.citer.to_json(),
            "usage": self.usage.to_json(),
        });
        if !self.responses_tools.is_empty() {
            snap["responses_tools"] = encode_responses_tools_map(&self.responses_tools);
        }
        snap
    }

    #[inline(never)]
    pub(crate) fn from_snapshot(v: &Value) -> Option<Self> {
        let obj = v.as_object()?;
        let active = obj.get("active").and_then(Value::as_object).and_then(|m| {
            let oi = m.get("oi")?.as_u64()? as usize;
            let item_id = m.get("id")?.as_str()?.to_string();
            let text = m.get("text")?.as_str()?.to_string();
            match m.get("kind")?.as_str()? {
                "th" => Some(ActiveItem::Thinking {
                    output_index: oi,
                    item_id,
                    text,
                    encrypted_content: m.get("enc").and_then(Value::as_str).map(str::to_string),
                }),
                "msg" => Some(ActiveItem::Message {
                    output_index: oi,
                    item_id,
                    text,
                    annotations: m
                        .get("anns")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default(),
                }),
                _ => None,
            }
        });
        Some(Self {
            id: obj.get("id")?.as_str()?.to_string(),
            model: obj.get("model")?.as_str()?.to_string(),
            responses_tools: decode_responses_tools_map(obj.get("responses_tools")),
            seq: obj.get("seq")?.as_u64()?,
            created: obj.get("created")?.as_bool()?,
            finished: obj.get("finished")?.as_bool()?,
            next_output_index: obj.get("next_oi")?.as_u64()? as usize,
            active,
            queued_tools: BTreeMap::new(),
            pending_anth_sig: obj
                .get("pending_anth_sig")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            pending_citations: Vec::new(),
            completed_output: obj
                .get("completed")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
            all_text: obj
                .get("all_text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            had_tool: obj.get("had_tool")?.as_bool()?,
            citer: obj
                .get("citer")
                .map(LineCiter::from_json)
                .unwrap_or_default(),
            usage: obj
                .get("usage")
                .map(CanonicalUsage::from_json)
                .unwrap_or_default(),
        })
    }
}
