//! Kiro 思考强度：按 `ListAvailableModels` 的 `additionalModelRequestFieldsSchema` 选择原生字段，
//! 否则对 Claude / Auto 走提示词预算（`<thinking_mode>` + `<max_thinking_length>`），并把回复开头的
//! `<thinking>…</thinking>` 拆回 Anthropic `thinking` 块。

use serde_json::{Map, Value, json};

/// 提示词预算档位（与 Kiro IDE / magpie 一致：xhigh 与 max 同为 50k）。
const BUDGETS: [(&str, u64); 5] = [
    ("low", 10_000),
    ("medium", 20_000),
    ("high", 30_000),
    ("xhigh", 50_000),
    ("max", 50_000),
];
/// 开启思考但未给出可识别档位时的预算。
const DEFAULT_BUDGET: u64 = 20_000;

/// 模型在 `additionalModelRequestFieldsSchema` 里声明的原生思考强度字段。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeEffort {
    /// 承载 `effort` 的字段：`output_config` 或 `reasoning`。
    pub path: String,
    /// schema 列出的档位（`effort.enum`，或 `^(a|b)$` 形式的 `effort.pattern`），原样保留。
    pub levels: Vec<String>,
    /// schema 的 `effort.default`。
    pub default: Option<String>,
    /// `thinking.type` 是否允许 `adaptive`（Claude 自适应思考需同时发送 `thinking.type`）。
    pub adaptive: bool,
    /// `thinking.type` 是否允许 `disabled`。
    pub can_disable: bool,
}

fn strings(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect()
}

/// `effort` 的档位：`enum`，否则解析 `^(low|medium)$` 形式的 `pattern`（Kiro 对部分模型这样声明）。
fn effort_levels(effort: &Value) -> Vec<String> {
    let listed = strings(effort.get("enum"));
    if !listed.is_empty() {
        return listed;
    }
    effort
        .get("pattern")
        .and_then(Value::as_str)
        .and_then(|p| p.strip_prefix("^(")?.strip_suffix(")$"))
        .filter(|alts| {
            alts.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '|' || c == '_' || c == '-')
        })
        .map(|alts| {
            alts.split('|')
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

impl NativeEffort {
    /// 从模型的 `additionalModelRequestFieldsSchema` 解析；schema 缺失或未声明档位时为 `None`。
    ///
    /// 只有 adaptive 模型才认 `output_config.effort`；GPT / Grok 等只声明 `reasoning.effort`。
    pub fn from_schema(schema: Option<&Value>) -> Option<Self> {
        let props = schema?.get("properties")?.as_object()?;
        let types = strings(
            props
                .get("thinking")
                .and_then(|t| t.pointer("/properties/type/enum")),
        );
        let adaptive = types.iter().any(|t| t == "adaptive");
        let can_disable = types.iter().any(|t| t == "disabled");
        ["output_config", "reasoning"].into_iter().find_map(|path| {
            if !adaptive && path != "reasoning" {
                return None;
            }
            let effort = props.get(path)?.pointer("/properties/effort")?;
            let levels = effort_levels(effort);
            (!levels.is_empty()).then(|| Self {
                path: path.to_string(),
                default: effort
                    .get("default")
                    .and_then(Value::as_str)
                    .filter(|d| levels.iter().any(|l| l == d))
                    .map(str::to_string),
                levels,
                adaptive,
                can_disable,
            })
        })
    }

    /// 存储用 JSON。
    pub fn to_json(&self) -> Value {
        json!({
            "path": self.path,
            "levels": self.levels,
            "default": self.default,
            "adaptive": self.adaptive,
            "can_disable": self.can_disable,
        })
    }

    /// 从 [`Self::to_json`] 的输出还原。
    pub fn from_json(v: &Value) -> Option<Self> {
        let path = v.get("path")?.as_str()?;
        if path != "output_config" && path != "reasoning" {
            return None;
        }
        let levels = strings(v.get("levels"));
        let flag = |k: &str| v.get(k).and_then(Value::as_bool).unwrap_or(false);
        (!levels.is_empty()).then(|| Self {
            path: path.to_string(),
            levels,
            default: v.get("default").and_then(Value::as_str).map(str::to_string),
            adaptive: flag("adaptive"),
            can_disable: flag("can_disable"),
        })
    }
}

/// 是否为走提示词预算的思考模型：Claude 系列与 `auto`。
pub fn thinks(model: &str) -> bool {
    let lower = model.trim().to_ascii_lowercase();
    lower.contains("claude") || lower == "auto"
}

/// 模型目录里展示的思考档位：有原生字段用 schema 档位，其余思考模型用预算档位。
pub fn catalog_efforts(model: &str, native: Option<&NativeEffort>) -> Vec<String> {
    match native {
        Some(n) => n.levels.clone(),
        None if thinks(model) => BUDGETS.iter().map(|(k, _)| (*k).to_string()).collect(),
        None => Vec::new(),
    }
}

/// 请求的 `output_config.effort`；顶层缺失时取最后一条消息上的（Claude Code 按轮次携带）。
fn requested_effort(req: &Value) -> Option<&str> {
    req.pointer("/output_config/effort")
        .and_then(Value::as_str)
        .or_else(|| {
            req.get("messages")?
                .as_array()?
                .iter()
                .rev()
                .find_map(|m| m.pointer("/output_config/effort").and_then(Value::as_str))
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn thinking_type(req: &Value) -> Option<&str> {
    req.pointer("/thinking/type").and_then(Value::as_str)
}

/// `thinking.type` 为 disabled / between_tools：客户端关闭了思考。
fn thinking_off(req: &Value) -> bool {
    matches!(thinking_type(req), Some("disabled" | "between_tools"))
}

/// `thinking.type` 为 enabled / adaptive：客户端要求思考（只有它算数，单独的 effort 不算）。
fn thinking_on(req: &Value) -> bool {
    matches!(thinking_type(req), Some("enabled" | "adaptive"))
}

/// 提示词思考预算；未开启思考（`thinking.type` 不是 enabled/adaptive）或模型不走预算时为 0。
///
/// 只带 `output_config.effort` 而没有 `thinking` 的请求（Claude Code 标题等旁路请求）不开思考。
pub fn thinking_budget(req: &Value, model: &str) -> u64 {
    if !thinking_on(req) || !thinks(model) {
        return 0;
    }
    match requested_effort(req) {
        Some(effort) => BUDGETS
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(effort))
            .map_or(DEFAULT_BUDGET, |(_, b)| *b),
        None => req
            .pointer("/thinking/budget_tokens")
            .and_then(Value::as_u64)
            .filter(|b| *b > 0)
            .unwrap_or(DEFAULT_BUDGET),
    }
}

/// 发往 Kiro 的 `additionalModelRequestFields`；为 `None` 时由调用方决定是否退回提示词预算。
///
/// - adaptive 模型：开启思考时发 `{thinking:{type:adaptive[,display]}, <path>:{effort}}`，未给档位时
///   只发 `thinking`（模型默认档位），档位不在 schema 里时为 `None`；关闭思考且 schema 允许时发
///   `{thinking:{type:disabled}}`；
/// - 仅 `reasoning.effort` 的模型：关闭思考映射为 `none`（模型列出时）。
pub fn native_fields(req: &Value, native: Option<&NativeEffort>) -> Option<Value> {
    let n = native?;
    if n.adaptive {
        if thinking_off(req) {
            return n
                .can_disable
                .then(|| json!({ "thinking": { "type": "disabled" } }));
        }
        if !thinking_on(req) {
            return None;
        }
        let mut thinking = Map::new();
        thinking.insert("type".into(), json!("adaptive"));
        if let Some(display) = req
            .pointer("/thinking/display")
            .and_then(Value::as_str)
            .filter(|d| matches!(*d, "summarized" | "omitted"))
        {
            thinking.insert("display".into(), json!(display));
        }
        let mut fields = Map::new();
        fields.insert("thinking".into(), Value::Object(thinking));
        if let Some(effort) = requested_effort(req) {
            if !n.levels.iter().any(|l| l == effort) {
                return None;
            }
            fields.insert(n.path.clone(), json!({ "effort": effort }));
        }
        return Some(Value::Object(fields));
    }
    let effort = if thinking_off(req) {
        "none"
    } else {
        requested_effort(req)?
    };
    n.levels
        .iter()
        .any(|l| l == effort)
        .then(|| json!({ n.path.clone(): { "effort": effort } }))
}

/// 注入到首轮 system 前的提示词预算标签。
pub fn budget_prompt(budget: u64) -> String {
    format!(
        "<thinking_mode>enabled</thinking_mode><max_thinking_length>{budget}</max_thinking_length>"
    )
}

const OPEN: &str = "<thinking>";
const CLOSE: &str = "</thinking>";

/// [`ThinkParser`] 拆出的片段。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Piece {
    /// 思考内容。
    Think(String),
    /// 正文。
    Text(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParseState {
    Unknown,
    Thinking,
    Text,
}

/// 把以 `<thinking>…</thinking>` 开头的回复拆成思考与正文；标签可跨任意分片。
#[derive(Debug)]
pub struct ThinkParser {
    state: ParseState,
    buf: String,
    said: bool,
    /// 刚读完 `</thinking>`：紧随的换行（可能落在后续分片里）不属于正文。
    after_close: bool,
}

impl Default for ThinkParser {
    fn default() -> Self {
        Self {
            state: ParseState::Unknown,
            buf: String::new(),
            said: false,
            after_close: false,
        }
    }
}

/// `s` 末尾与 `tag` 前缀重合的最长长度（不含整个 `tag`）。
fn partial_suffix(s: &str, tag: &str) -> usize {
    (1..tag.len().min(s.len() + 1))
        .rev()
        .find(|&n| s.ends_with(&tag[..n]))
        .unwrap_or(0)
}

/// 去掉 `buf` 开头的换行，返回是否还剩内容。
fn drop_leading_newlines(buf: &mut String) -> bool {
    let n = buf.len() - buf.trim_start_matches(['\r', '\n']).len();
    buf.drain(..n);
    !buf.is_empty()
}

impl ThinkParser {
    /// 喂入一段正文增量，返回可立即输出的片段。
    pub fn feed(&mut self, s: &str) -> Vec<Piece> {
        self.buf.push_str(s);
        let mut out = Vec::new();
        loop {
            match self.state {
                ParseState::Unknown => {
                    let t = self.buf.trim_start_matches([' ', '\t', '\r', '\n']);
                    if let Some(rest) = t.strip_prefix(OPEN) {
                        self.buf = rest.to_string();
                        self.state = ParseState::Thinking;
                        continue;
                    }
                    if t.len() < OPEN.len() && OPEN.starts_with(t) {
                        return out;
                    }
                    self.state = ParseState::Text;
                }
                ParseState::Thinking => {
                    if !self.said && !drop_leading_newlines(&mut self.buf) {
                        return out;
                    }
                    if let Some(i) = self.buf.find(CLOSE) {
                        if i > 0 {
                            out.push(Piece::Think(self.buf[..i].to_string()));
                            self.said = true;
                        }
                        self.buf.drain(..i + CLOSE.len());
                        self.state = ParseState::Text;
                        self.after_close = true;
                        continue;
                    }
                    let n = self.buf.len() - partial_suffix(&self.buf, CLOSE);
                    if n > 0 {
                        out.push(Piece::Think(self.buf[..n].to_string()));
                        self.buf.drain(..n);
                        self.said = true;
                    }
                    return out;
                }
                ParseState::Text => {
                    if self.after_close {
                        if !drop_leading_newlines(&mut self.buf) {
                            return out;
                        }
                        self.after_close = false;
                    }
                    if !self.buf.is_empty() {
                        out.push(Piece::Text(std::mem::take(&mut self.buf)));
                    }
                    return out;
                }
            }
        }
    }

    /// 流结束时输出残留内容。
    pub fn end(&mut self) -> Option<Piece> {
        if self.buf.is_empty() {
            return None;
        }
        let text = std::mem::take(&mut self.buf);
        let piece = if self.state == ParseState::Thinking {
            Piece::Think(text)
        } else {
            Piece::Text(text)
        };
        if self.state == ParseState::Unknown {
            self.state = ParseState::Text;
        }
        Some(piece)
    }
}
