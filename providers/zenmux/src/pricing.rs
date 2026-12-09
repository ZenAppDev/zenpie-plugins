//! ZenMux 模型单价提取（与 `magpie-zenmux/src/pricing.mjs` 对齐）。
//!
//! 仅在定价可无歧义地表示为「统一 USD / 百万 token」且不含额外媒体/按次计费项时才输出 `cost`，
//! 避免把阶梯价、条件价或图片/视频/音频附加费错误地折算成固定单价。

use serde_json::{Map, Value, json};

const USD: &str = "USD";
const PER_MILLION_TOKENS: &str = "perMTokens";

const REPRESENTABLE_FEES: &[&str] = &[
    "prompt",
    "completion",
    "input_cache_read",
    "input_cache_write",
    "input_cache_write_5_min",
    "input_cache_write_1_h",
];

const MEDIA_FEES: &[&str] = &[
    "image",
    "image_input",
    "image_output",
    "image_input_cache",
    "audio",
    "audio_input",
    "audio_cache_read",
    "video",
    "audio_and_video",
    "request",
];

/// 从前端详情接口的扁平价格字段提取的备用价格（单位：USD / M tokens）。
#[derive(Debug, Clone, Default)]
pub struct FlatPrices {
    pub prompt: Option<f64>,
    pub completion: Option<f64>,
    pub cache_read: Option<f64>,
    pub cache_write: Option<f64>,
}

/// 解析数字或数字字符串（ZenMux 前端接口常把价格与 `feeRate` 序列化为字符串）。
fn parse_finite_number(value: Option<&Value>) -> Option<f64> {
    let v = value?;
    let n = match v {
        Value::Number(num) => num.as_f64()?,
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return None;
            }
            trimmed.parse::<f64>().ok()?
        }
        _ => return None,
    };
    n.is_finite().then_some(n)
}

/// 前端接口对没有价格的字段会写 `"0"` / `0`，只在严格大于 0 时采纳。
pub fn parse_flat_price(value: Option<&Value>) -> Option<f64> {
    parse_finite_number(value).filter(|&n| n > 0.0)
}

/// 要求某一类费用的全部条目都是无条件、USD、perMTokens 且值一致的非负数。
fn uniform_price(rows: Option<&Value>) -> Option<f64> {
    let items = rows?.as_array()?;
    if items.is_empty() {
        return None;
    }
    let mut price: Option<f64> = None;
    for row in items {
        let obj = row.as_object()?;
        if obj.get("currency").and_then(Value::as_str) != Some(USD)
            || obj.get("unit").and_then(Value::as_str) != Some(PER_MILLION_TOKENS)
        {
            return None;
        }
        if let Some(cond) = obj.get("conditions")
            && !cond.is_null()
            && !cond.as_object().is_some_and(Map::is_empty)
        {
            return None;
        }
        let value = parse_finite_number(obj.get("value")).filter(|&n| n >= 0.0)?;
        match price {
            None => price = Some(value),
            Some(prev) if (value - prev).abs() > f64::EPSILON => return None,
            Some(_) => {}
        }
    }
    price
}

fn cache_write_price(pricings: Option<&Value>) -> Option<f64> {
    let obj = pricings?.as_object()?;
    if let Some(plain) = uniform_price(obj.get("input_cache_write")) {
        return Some(plain);
    }
    let short = uniform_price(obj.get("input_cache_write_5_min"));
    let long = uniform_price(obj.get("input_cache_write_1_h"));
    match (short, long) {
        (Some(s), Some(l)) => ((s - l).abs() <= f64::EPSILON).then_some(s),
        (Some(s), None) => Some(s),
        (None, Some(l)) => Some(l),
        (None, None) => None,
    }
}

fn has_media_fee(variable_pricings: &[Value]) -> bool {
    for item in variable_pricings {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let Some(code) = obj.get("feeItemCode").and_then(Value::as_str) else {
            continue;
        };
        if !MEDIA_FEES.contains(&code) {
            continue;
        }
        if let Some(records) = obj.get("feeRecords").and_then(Value::as_array) {
            for record in records {
                if parse_finite_number(record.get("feeRate")).is_some_and(|r| r > 0.0) {
                    return true;
                }
            }
        }
    }
    false
}

fn representable(pricings: Option<&Value>, variable_pricings: &[Value]) -> bool {
    if let Some(obj) = pricings.and_then(Value::as_object) {
        for fee in REPRESENTABLE_FEES {
            if let Some(rows) = obj.get(*fee)
                && uniform_price(Some(rows)).is_none()
            {
                return false;
            }
        }
        let short = uniform_price(obj.get("input_cache_write_5_min"));
        let long = uniform_price(obj.get("input_cache_write_1_h"));
        if let (Some(s), Some(l)) = (short, long)
            && (s - l).abs() > f64::EPSILON
        {
            return false;
        }
    }
    !has_media_fee(variable_pricings)
}

/// 归一化 PAYG 模型单价：`{input, output, cache: {read?, write?}}`（USD / 百万 token）。
///
/// Builder Plan 按 Flows 订阅计费，调用方不应输出该字段。
pub fn model_cost(
    pricings: Option<&Value>,
    flat: Option<&FlatPrices>,
    variable_pricings: &[Value],
) -> Option<Value> {
    if !representable(pricings, variable_pricings) {
        return None;
    }
    let obj = pricings.and_then(Value::as_object);
    let mut input = 0.0;
    let mut output = 0.0;
    let mut priced = false;

    let prompt_rate = match obj.and_then(|o| o.get("prompt")) {
        Some(rows) => uniform_price(Some(rows)),
        None => flat.and_then(|f| f.prompt),
    };
    if let Some(rate) = prompt_rate {
        input = rate;
        priced = true;
    }

    let completion_rate = match obj.and_then(|o| o.get("completion")) {
        Some(rows) => uniform_price(Some(rows)),
        None => flat.and_then(|f| f.completion),
    };
    if let Some(rate) = completion_rate {
        output = rate;
        priced = true;
    }

    if !priced {
        return None;
    }

    let mut cache = Map::new();
    let read = uniform_price(obj.and_then(|o| o.get("input_cache_read")))
        .or_else(|| flat.and_then(|f| f.cache_read));
    if let Some(rate) = read.filter(|&r| r > 0.0) {
        cache.insert("read".into(), json!(rate));
    }
    let write = cache_write_price(pricings).or_else(|| flat.and_then(|f| f.cache_write));
    if let Some(rate) = write.filter(|&r| r > 0.0) {
        cache.insert("write".into(), json!(rate));
    }

    Some(json!({
        "input": input,
        "output": output,
        "cache": Value::Object(cache),
    }))
}
