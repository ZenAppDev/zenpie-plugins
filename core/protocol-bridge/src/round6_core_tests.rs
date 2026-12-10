//! Round 6 核心协议桥接回归测试（覆盖 D1/D2/D3/D4/D6/V4/V5/V6）。

mod headers_and_vendors;
mod responses_and_ids;

use serde_json::Value;

use crate::codecs::SseParser;

fn parse_sse_json_events(raw: &[u8]) -> Vec<(Option<String>, Value)> {
    let mut parser = SseParser::default();
    let mut frames = parser.push(raw);
    frames.extend(parser.finish());
    frames
        .into_iter()
        .filter_map(|f| {
            let trimmed = f.data.trim();
            if trimmed.is_empty() || trimmed == "[DONE]" {
                return None;
            }
            serde_json::from_str::<Value>(trimmed)
                .ok()
                .map(|v| (f.event, v))
        })
        .collect()
}

fn is_valid_anthropic_tool_id(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}
