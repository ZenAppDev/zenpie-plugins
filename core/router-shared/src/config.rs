//! 路由组动态决策配置解析、默认值钳制与候选 ID 归一化。

use std::collections::BTreeSet;

use serde_json::{Value, json};

/// 默认决策超时上限（毫秒）。
pub const DEFAULT_TIMEOUT_MS: u64 = 800;
/// 决策超时硬下限（毫秒）。
pub const MIN_TIMEOUT_MS: u64 = 200;
/// 决策超时硬上限（毫秒）。
pub const MAX_TIMEOUT_MS: u64 = 3_000;
/// 默认最低采纳置信度。
pub const DEFAULT_MIN_CONFIDENCE: f64 = 0.6;
/// 默认会话亲和滑动有效期（秒，60 分钟）。
pub const DEFAULT_AFFINITY_TTL_SECS: u64 = 3_600;
/// 默认熔断冷却时长（秒）。
pub const DEFAULT_COOLDOWN_SECS: u64 = 30;
/// 默认全局会话亲和容量上限。
pub const DEFAULT_AFFINITY_CAPACITY: usize = 10_000;
/// 保留的无明确匹配哨兵 ID。
pub const NONE_SENTINEL: &str = "__none__";

/// 决策后端协议类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecisionKind {
    /// Jev 原生协议：`POST {base_url}/systemone`。
    SystemOne,
    /// OpenAI 兼容聊天协议：`POST {base_url}/chat/completions`。
    OpenAiChat,
}

impl DecisionKind {
    /// 线协议名称。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SystemOne => "systemone",
            Self::OpenAiChat => "openai_chat",
        }
    }

    /// 设置页展示名。
    pub fn label(self) -> &'static str {
        match self {
            Self::SystemOne => "Jev",
            Self::OpenAiChat => "OpenAI",
        }
    }

    /// 从配置串解析。
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "systemone" => Some(Self::SystemOne),
            "openai_chat" => Some(Self::OpenAiChat),
            _ => None,
        }
    }
}

/// 解析后的路由组决策配置。
#[derive(Debug, Clone, PartialEq)]
pub struct DecisionConfig {
    pub enabled: bool,
    pub kind: Option<DecisionKind>,
    pub base_url: String,
    pub model: String,
    pub pool: String,
    pub timeout_ms: u64,
    pub min_confidence: f64,
    pub affinity_ttl_secs: u64,
    pub cooldown_secs: u64,
    pub affinity_capacity: usize,
    pub instructions: Option<String>,
}

impl DecisionConfig {
    /// 从路由组 JSON 与顶层 `settings` 解析决策配置；无 `decision` 或 `enabled != true` 时返回 `None`。
    pub fn from_route(route: &Value, settings: &Value) -> Option<Self> {
        let dec = route.get("decision")?.as_object()?;
        if dec.get("enabled").and_then(Value::as_bool) != Some(true) {
            return None;
        }
        let kind = dec
            .get("kind")
            .and_then(Value::as_str)
            .and_then(DecisionKind::parse);
        let base_url = dec
            .get("base_url")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string();
        let model = dec
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string();
        let pool = dec
            .get("pool")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string();
        let timeout_ms = dec
            .get("timeout_ms")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_TIMEOUT_MS)
            .clamp(MIN_TIMEOUT_MS, MAX_TIMEOUT_MS);
        let min_confidence = dec
            .get("min_confidence")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite())
            .map_or(DEFAULT_MIN_CONFIDENCE, |v| v.clamp(0.0, 1.0));
        let affinity_ttl_secs = dec
            .get("affinity_ttl_secs")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_AFFINITY_TTL_SECS)
            .clamp(1, 86_400 * 7);
        let cooldown_secs = dec
            .get("cooldown_secs")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_COOLDOWN_SECS)
            .clamp(1, 3_600);
        let raw_cap = dec
            .get("affinity_capacity")
            .and_then(Value::as_u64)
            .or_else(|| settings.get("affinity_capacity").and_then(Value::as_u64))
            .unwrap_or(DEFAULT_AFFINITY_CAPACITY as u64);
        let affinity_capacity = (raw_cap as usize).clamp(1, DEFAULT_AFFINITY_CAPACITY);
        let instructions = dec
            .get("instructions")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        Some(Self {
            enabled: true,
            kind,
            base_url,
            model,
            pool,
            timeout_ms,
            min_confidence,
            affinity_ttl_secs,
            cooldown_secs,
            affinity_capacity,
            instructions,
        })
    }

    /// 滑动有效期（毫秒）。
    pub fn affinity_ttl_ms(&self) -> u64 {
        self.affinity_ttl_secs.saturating_mul(1_000)
    }

    /// 熔断冷却时长（毫秒）。
    pub fn cooldown_ms(&self) -> u64 {
        self.cooldown_secs.saturating_mul(1_000)
    }
}

/// 归一化后的候选条目。
#[derive(Debug, Clone)]
pub struct ResolvedCandidate {
    /// 原始候选配置 JSON。
    pub raw: Value,
    /// 同组唯一稳定候选 ID（非空且不等于 `"__none__"`）。
    pub id: String,
    /// 配置中是否显式填写了 `id`。
    pub explicit_id: bool,
    /// 候选说明（供决策模型 `criteria` / 提示词使用）。
    pub description: String,
    /// 是否支持图片输入（缺省 `true`，仅显式 `false` 时不支持）。
    pub supports_images: bool,
    /// 故障熔断键（`plugin/provider/model` 或 `peer:<peer_id>/model`）。
    pub key: String,
    /// 选路命中的规范上游协议（同协议为入站协议；跨协议为 `translatable_protocols` 命中的目标协议；未限制协议的 Peer 为 `None`）。
    pub selected_protocol: Option<String>,
    /// 是否为跨协议转换候选（Tier 2）。
    pub cross_protocol: bool,
}

impl ResolvedCandidate {
    /// 归一化为网关认识的候选输出形态。
    pub fn emit(
        &self,
        route_allows_cross_zone: bool,
        route_allows_translation: bool,
        include_id: bool,
    ) -> Value {
        let allow_tx = self
            .raw
            .get("allow_protocol_translation")
            .and_then(Value::as_bool)
            .unwrap_or(route_allows_translation);
        let mut out = if crate::is_peer(&self.raw) {
            let allow = self
                .raw
                .get("allow_cross_zone_fallback")
                .and_then(Value::as_bool)
                .unwrap_or(route_allows_cross_zone);
            let mut obj = json!({
                "target": "peer",
                "peer_id": crate::peer_id_of(&self.raw),
                "model": self.raw.get("model"),
                "allow_cross_zone_fallback": allow,
            });
            if self.cross_protocol
                && let Some(proto) = self.selected_protocol.as_deref()
            {
                obj["protocol"] = Value::String(proto.to_string());
            }
            if !allow_tx {
                obj["allow_protocol_translation"] = Value::Bool(false);
            }
            obj
        } else {
            let mut obj = json!({
                "target": "provider",
                "plugin": self.raw.get("plugin"),
                "provider": self.raw.get("provider"),
                "pool": self.raw.get("pool").cloned().unwrap_or_else(|| self.raw.get("provider").cloned().unwrap_or(Value::Null)),
                "model": self.raw.get("model"),
            });
            if let Some(proto) = self.selected_protocol.as_deref() {
                obj["protocol"] = Value::String(proto.to_string());
            }
            if !allow_tx {
                obj["allow_protocol_translation"] = Value::Bool(false);
            }
            obj
        };
        if (include_id || self.explicit_id)
            && let Some(obj) = out.as_object_mut()
        {
            obj.insert("id".to_string(), Value::String(self.id.clone()));
        }
        out
    }
}

/// 为路由组内全部候选分配稳定的归一化 `id`、`description`、`supports_images` 与熔断键。
pub fn resolve_candidates(raw_candidates: &[Value]) -> Vec<ResolvedCandidate> {
    let mut used_ids = BTreeSet::new();
    let mut out = Vec::with_capacity(raw_candidates.len());
    for (idx, raw) in raw_candidates.iter().enumerate() {
        let explicit = raw
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let explicit_id = explicit.is_some();
        let base_id = match explicit {
            Some(s) if s != NONE_SENTINEL => s.to_string(),
            Some(_) => format!("{NONE_SENTINEL}_{idx}"),
            None => format!("cand_{idx}"),
        };
        let mut id = base_id.clone();
        if used_ids.contains(&id) {
            id = format!("{base_id}_{idx}");
            let mut n = 1usize;
            while used_ids.contains(&id) {
                id = format!("{base_id}_{idx}_{n}");
                n += 1;
            }
        }
        used_ids.insert(id.clone());

        let description = raw
            .get("description")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or_else(|| crate::describe_candidate(raw), str::to_string);

        let supports_images = raw
            .get("supports_images")
            .and_then(Value::as_bool)
            .unwrap_or(true);

        let key = crate::candidate_key(raw);
        out.push(ResolvedCandidate {
            raw: raw.clone(),
            id,
            explicit_id,
            description,
            supports_images,
            key,
            selected_protocol: None,
            cross_protocol: false,
        });
    }
    out
}

/// 推算全局亲和容量上限：优先首个开启决策路由组的 `affinity_capacity`，再看顶层 `settings.affinity_capacity`，默认 10,000。
pub fn effective_global_capacity(settings: &Value) -> usize {
    if let Some(routes) = settings.get("routes").and_then(Value::as_array) {
        for r in routes {
            if let Some(cfg) = DecisionConfig::from_route(r, settings) {
                return cfg.affinity_capacity;
            }
        }
    }
    settings
        .get("affinity_capacity")
        .and_then(Value::as_u64)
        .map_or(DEFAULT_AFFINITY_CAPACITY, |v| {
            (v as usize).clamp(1, DEFAULT_AFFINITY_CAPACITY)
        })
}
