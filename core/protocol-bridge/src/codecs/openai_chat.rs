//! OpenAI Chat Completions (`POST /v1/chat/completions`) 编解码器与增量 SSE 状态机。

pub(crate) mod models;
mod request_decode;
mod request_encode;
mod response;
mod schema;
mod stream;
#[cfg(test)]
mod tests;

pub(crate) use models::is_known_effort_family;
pub use request_decode::decode_request;
pub use request_encode::encode_request;
pub use response::{decode_error, decode_response, encode_error, encode_response};
pub use stream::{StreamDecoder, StreamEncoder};
