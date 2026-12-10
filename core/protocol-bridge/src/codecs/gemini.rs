//! Google Gemini (`POST /v1beta/models/{model}:generateContent` / `:streamGenerateContent`) 编解码器与增量 SSE 状态机。

mod request_decode;
mod request_encode;
mod response;
mod schema;
mod stream;

pub use request_decode::decode_request;
pub use request_encode::encode_request;
pub use response::{decode_error, decode_response, encode_error, encode_response};
pub use stream::{StreamDecoder, StreamEncoder};

const GEMINI_NAME_LEAD: &str = "_x_";

/// 解析 Gemini 主版本号（如 `gemini-3.5-flash` -> 3、`gemini-4-pro` -> 4、`gemini-2.5-pro` -> 2）。
fn gemini_generation(model: &str) -> u32 {
    let lower = model.trim().to_ascii_lowercase();
    let bare = lower.strip_prefix("models/").unwrap_or(&lower);
    let Some(pos) = bare.find("gemini-") else {
        return 0;
    };
    let rest = &bare[pos + "gemini-".len()..];
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().unwrap_or(0)
}

fn is_gemini_2_5_pro(model: &str) -> bool {
    let lower = model.trim().to_ascii_lowercase();
    let bare = lower.strip_prefix("models/").unwrap_or(&lower);
    bare.contains("gemini-2.5-pro")
}

/// 规范化并校验 Gemini `inlineData` 官方支持的图片 MIME（`image/jpg` 归一化为 `image/jpeg`）。
fn normalize_gemini_image_mime(media_type: &str) -> Option<&'static str> {
    let base = media_type
        .split(';')
        .next()
        .unwrap_or(media_type)
        .trim()
        .to_ascii_lowercase();
    match base.as_str() {
        "image/jpg" | "image/jpeg" => Some("image/jpeg"),
        "image/png" => Some("image/png"),
        "image/webp" => Some("image/webp"),
        "image/heic" => Some("image/heic"),
        "image/heif" => Some("image/heif"),
        _ => None,
    }
}

/// Gemini 函数名必须以字母或下划线开头；以数字/符号开头或自身以 `_x_` 开头时加 `_x_` 前缀，确保单射可逆。
fn gemini_func_name(name: &str) -> String {
    if name.starts_with(GEMINI_NAME_LEAD) {
        return format!("{GEMINI_NAME_LEAD}{name}");
    }
    if let Some(first) = name.bytes().next()
        && !(first.is_ascii_alphabetic() || first == b'_')
    {
        return format!("{GEMINI_NAME_LEAD}{name}");
    }
    name.to_string()
}

fn decode_gemini_func_name(name: &str) -> String {
    let stripped = name
        .strip_prefix("default_api:")
        .or_else(|| name.strip_prefix("default_api."))
        .unwrap_or(name);
    stripped
        .strip_prefix(GEMINI_NAME_LEAD)
        .unwrap_or(stripped)
        .to_string()
}

/// 为缺失 `id` 的 Gemini `functionCall` 生成跨回合不碰撞的确定性 ID。
fn synth_gemini_call_id(resp_id: &str, idx: usize) -> String {
    let tag: String = resp_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
        .rev()
        .take(12)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    if tag.is_empty() {
        format!("call_gemini_{idx}")
    } else {
        format!("call_g_{tag}_{idx}")
    }
}
