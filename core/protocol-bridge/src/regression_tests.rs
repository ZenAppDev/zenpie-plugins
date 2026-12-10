mod core_codecs;
mod core_stream_and_turns;
mod round2;
mod round3_and_4;
mod round5_part1;
mod round5_part2;

use serde_json::Value;

use crate::codecs::{SseParser, StreamDecoder};
use crate::ir::{CanonicalStreamEvent, ProtocolKind};

fn collect_sse_json_events(bytes: &[u8]) -> Vec<(Option<String>, Value)> {
    let mut parser = SseParser::default();
    let mut frames = parser.push(bytes);
    frames.extend(parser.finish());
    frames
        .into_iter()
        .filter(|f| f.data != "[DONE]" && !f.data.trim().is_empty())
        .map(|f| {
            let v: Value = serde_json::from_str(&f.data)
                .unwrap_or_else(|e| panic!("invalid SSE json {}: {e}", f.data));
            (f.event, v)
        })
        .collect()
}

fn decode_stream_events(proto: ProtocolKind, bytes: &[u8]) -> Vec<CanonicalStreamEvent> {
    let mut parser = SseParser::default();
    let mut dec = StreamDecoder::new(proto);
    let mut out = Vec::new();
    for f in parser.push(bytes) {
        out.extend(dec.decode_frame(&f));
    }
    for f in parser.finish() {
        out.extend(dec.decode_frame(&f));
    }
    out.extend(dec.finish());
    out
}
