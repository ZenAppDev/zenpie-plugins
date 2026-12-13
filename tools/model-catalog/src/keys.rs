//! `models.dev` 厂商与聚合器目录键映射、版本分隔符互换与无版本同族回退键推导。

/// 多厂商聚合器目录（在跨目录全局兜底时排在直连厂商目录之后）。
pub const AGGREGATOR_CATALOGS: &[&str] = &[
    "openrouter",
    "vercel",
    "cloudflare-ai-gateway",
    "opencode",
    "kilo",
    "nano-gpt",
    "zenmux",
    "github-copilot",
    "github-models",
    "requesty",
    "togetherai",
    "fireworks-ai",
    "siliconflow",
    "siliconflow-cn",
    "poe",
    "abacus",
    "302ai",
];

/// 主流聚合器目录（兜底检索 `<any_vendor>/<cand>` 条目）。
pub const MAJOR_AGGREGATOR_CATALOGS: &[&str] = &[
    "openrouter",
    "vercel",
    "cloudflare-ai-gateway",
    "opencode",
    "kilo",
    "nano-gpt",
];

/// 判断模型标识是否属于 OpenAI `o` 系列推理模型（`o1`、`o3`、`o4-mini` 等）。
pub fn is_openai_o_series(bare: &str) -> bool {
    let bytes = bare.as_bytes();
    if bytes.len() < 2 || bytes[0] != b'o' || !bytes[1].is_ascii_digit() {
        return false;
    }
    bytes.len() == 2 || matches!(bytes[2], b'-' | b'.' | b'_')
}

/// 剥离中转渠道方括号前缀（`[vip]`）、路径前缀（`vendor/`）与 Bedrock 区域前缀。
pub fn bare_model_id(model_id: &str) -> String {
    let mut s = model_id.trim().to_ascii_lowercase();
    if s.starts_with('[')
        && let Some(end) = s.find(']')
    {
        let tail = s[end + 1..].trim();
        if !tail.is_empty() {
            s = tail.to_string();
        }
    }
    let tail = s.rsplit_once('/').map_or(s.as_str(), |(_, t)| t).trim();
    for bedrock_prefix in [
        "us.anthropic.",
        "eu.anthropic.",
        "apac.anthropic.",
        "global.anthropic.",
        "anthropic.",
    ] {
        if let Some(rest) = tail.strip_prefix(bedrock_prefix)
            && !rest.is_empty()
        {
            return rest.to_string();
        }
    }
    tail.to_string()
}

/// 判断 `(plugin_id, provider_id)` 是否属于多厂商聚合器或通用中转适配器。
pub fn is_catalog_aggregator(plugin_id: &str, provider_id: &str) -> bool {
    let plugin_lower = plugin_id.trim().to_ascii_lowercase();
    let provider_lower = provider_id.trim().to_ascii_lowercase();
    matches!(
        plugin_lower.as_str(),
        "provider-zenmux"
            | "provider-openrouter"
            | "provider-custom"
            | "provider-std"
            | "provider-copilot"
            | "provider-minimax"
            | "provider-vercel"
            | "provider-siliconflow"
    ) || AGGREGATOR_CATALOGS
        .iter()
        .any(|&agg| provider_lower == agg || provider_lower.starts_with(&format!("{agg}-")))
        || provider_lower == "copilot"
        || provider_lower.starts_with("copilot-")
}

/// 将任意厂商/别名归一化为标准 maker 目录标识。
pub fn normalize_maker_catalog(vendor: &str) -> Option<&'static str> {
    let v = vendor.trim().to_ascii_lowercase();
    if v.is_empty() {
        return None;
    }
    if matches!(v.as_str(), "anthropic" | "claude") || v.starts_with("anthropic") {
        return Some("anthropic");
    }
    if v == "openai" || v.starts_with("openai-") {
        return Some("openai");
    }
    if matches!(
        v.as_str(),
        "google" | "gemini" | "google-ai-studio" | "google-vertex" | "vertex"
    ) || v.starts_with("google-")
        || v.starts_with("gemini-")
    {
        return Some("google");
    }
    if v == "deepseek" || v.starts_with("deepseek-") {
        return Some("deepseek");
    }
    if matches!(
        v.as_str(),
        "z-ai" | "zai" | "zhipu" | "zhipuai" | "glm" | "bigmodel"
    ) || v.starts_with("glm-")
        || v.starts_with("zhipu")
    {
        return Some("zhipuai");
    }
    if v == "minimax" || v.starts_with("minimax-") {
        return Some("minimax");
    }
    if matches!(v.as_str(), "moonshot" | "moonshotai" | "kimi") || v.starts_with("moonshot") {
        return Some("moonshotai");
    }
    if matches!(v.as_str(), "qwen" | "alibaba" | "alibaba-cn" | "dashscope")
        || v.starts_with("alibaba")
        || v.starts_with("qwen")
    {
        return Some("alibaba");
    }
    if matches!(v.as_str(), "x-ai" | "xai" | "grok") {
        return Some("xai");
    }
    if matches!(v.as_str(), "xiaomi" | "mimo") {
        return Some("xiaomi");
    }
    if matches!(v.as_str(), "bytedance" | "volcengine" | "ark" | "doubao")
        || v.starts_with("volcengine")
    {
        return Some("volcengine");
    }
    if matches!(v.as_str(), "stepfun" | "step") {
        return Some("stepfun");
    }
    if matches!(v.as_str(), "meta" | "meta-models" | "meta-contributor") || v.starts_with("meta-") {
        return Some("meta");
    }
    if v == "upstage" || v.starts_with("upstage-") {
        return Some("upstage");
    }
    if v == "mistral" || v == "mistralai" || v.starts_with("mistral-") {
        return Some("mistral");
    }
    if v == "cohere" || v.starts_with("cohere-") {
        return Some("cohere");
    }
    if v == "perplexity" || v.starts_with("perplexity-") {
        return Some("perplexity");
    }
    if matches!(v.as_str(), "nova" | "amazon" | "amazon-bedrock") || v.starts_with("nova-") {
        return Some("nova");
    }
    if v == "inception" || v.starts_with("inception-") {
        return Some("inception");
    }
    None
}

/// 根据裸模型 ID 前缀推断归属 maker 目录标识。
pub fn infer_maker_from_bare(bare: &str) -> Option<&'static str> {
    if bare.contains("claude") || bare.starts_with("fable-") || bare.starts_with("mythos-") {
        return Some("anthropic");
    }
    if bare.starts_with("gpt-") || bare.starts_with("codex-") || is_openai_o_series(bare) {
        return Some("openai");
    }
    if bare.starts_with("gemini-") {
        return Some("google");
    }
    if bare.starts_with("deepseek-") {
        return Some("deepseek");
    }
    if bare.starts_with("glm-") {
        return Some("zhipuai");
    }
    if bare.starts_with("minimax-") {
        return Some("minimax");
    }
    if bare.starts_with("kimi-") {
        return Some("moonshotai");
    }
    if bare.starts_with("qwen") || bare.starts_with("qwq") || bare.starts_with("qvq") {
        return Some("alibaba");
    }
    if bare.starts_with("grok-") {
        return Some("xai");
    }
    if bare.starts_with("mimo-") {
        return Some("xiaomi");
    }
    if bare.starts_with("doubao-") {
        return Some("volcengine");
    }
    if bare.starts_with("step-") {
        return Some("stepfun");
    }
    if bare.starts_with("muse-") {
        return Some("meta");
    }
    if bare.starts_with("solar-") {
        return Some("upstage");
    }
    if bare.starts_with("codestral-")
        || bare.starts_with("ministral-")
        || bare.starts_with("magistral-")
        || bare.starts_with("mistral-")
        || bare.starts_with("pixtral-")
        || bare.starts_with("devstral-")
    {
        return Some("mistral");
    }
    if bare.starts_with("command-") {
        return Some("cohere");
    }
    if bare.starts_with("sonar-") {
        return Some("perplexity");
    }
    if bare.starts_with("nova-") {
        return Some("nova");
    }
    if bare.starts_with("mercury-") {
        return Some("inception");
    }
    None
}

/// 返回指定 maker 对应的 `models.dev` 候选目录键列表。
pub fn maker_catalog_keys(maker: &str) -> &'static [&'static str] {
    match maker {
        "anthropic" => &["anthropic"],
        "openai" => &["openai"],
        "google" => &["google", "google-vertex"],
        "deepseek" => &["deepseek"],
        "zhipuai" => &["zhipuai", "zai", "zhipuai-coding-plan"],
        "minimax" => &["minimax", "minimax-cn"],
        "moonshotai" => &["moonshotai", "moonshotai-cn"],
        "alibaba" => &["alibaba", "alibaba-cn"],
        "xai" => &["xai"],
        "xiaomi" => &["xiaomi"],
        "volcengine" => &["volcengine", "bytedance"],
        "stepfun" => &["stepfun"],
        "meta" => &["meta", "meta-models", "meta-contributor"],
        "upstage" => &["upstage"],
        "mistral" => &["mistral"],
        "cohere" => &["cohere"],
        "perplexity" => &["perplexity"],
        "nova" => &["nova", "amazon-bedrock"],
        "inception" => &["inception"],
        _ => &[],
    }
}

/// 合并 canonical maker 别名与显式 `<vendor>/` 前缀，生成有序的厂商目录查找键。
pub fn build_vendor_catalog_keys(
    explicit_vendor: Option<&str>,
    makers: &[&'static str],
) -> Vec<String> {
    let mut keys = Vec::new();
    let push_uniq = |list: &mut Vec<String>, val: &str| {
        if !val.is_empty() && !list.iter().any(|existing| existing == val) {
            list.push(val.to_string());
        }
    };
    for maker in makers {
        for &k in maker_catalog_keys(maker) {
            push_uniq(&mut keys, k);
        }
    }
    if let Some(ev) = explicit_vendor {
        let ev_lower = ev.trim().to_ascii_lowercase();
        push_uniq(&mut keys, &ev_lower);
        for suffix in ["-models", "-contributor", "-ai", "-labs"] {
            if let Some(head) = ev_lower.strip_suffix(suffix) {
                push_uniq(&mut keys, head);
            }
        }
    }
    keys
}

/// 将任意 `provider_id` 从右向左剥离套餐/区域后缀，生成有序的 `models.dev` 供应商目录键。
pub fn normalize_provider_catalog_key(provider_id: &str) -> Vec<String> {
    let lower = provider_id.trim().to_ascii_lowercase();
    let mut keys = Vec::new();
    if lower.is_empty() {
        return keys;
    }
    let push_uniq = |list: &mut Vec<String>, val: &str| {
        if !val.is_empty() && !list.iter().any(|existing| existing == val) {
            list.push(val.to_string());
        }
    };
    if lower == "copilot" || lower == "github-copilot" || lower.starts_with("copilot-") {
        push_uniq(&mut keys, "github-copilot");
    }
    if let Some(maker) = normalize_maker_catalog(&lower) {
        for &k in maker_catalog_keys(maker) {
            push_uniq(&mut keys, k);
        }
    }
    push_uniq(&mut keys, &lower);
    let mut cur = lower.as_str();
    while let Some((prefix, _)) = cur.rsplit_once('-') {
        if prefix.is_empty() {
            break;
        }
        push_uniq(&mut keys, prefix);
        if let Some(maker) = normalize_maker_catalog(prefix) {
            for &k in maker_catalog_keys(maker) {
                push_uniq(&mut keys, k);
            }
        }
        cur = prefix;
    }
    keys
}

fn swap_version_sep(s: &str, from: u8, to: u8) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = bytes.to_vec();
    let mut changed = false;
    for i in 1..bytes.len().saturating_sub(1) {
        if bytes[i] == from && bytes[i - 1].is_ascii_digit() && bytes[i + 1].is_ascii_digit() {
            out[i] = to;
            changed = true;
        }
    }
    if changed {
        String::from_utf8(out).ok()
    } else {
        None
    }
}

fn strip_trailing_model_tags(bare: &str) -> String {
    let mut s = bare.to_string();
    if let Some((head, _)) = s.split_once('@')
        && !head.is_empty()
    {
        s = head.to_string();
    }
    for suffix in [":free", ":exacto", ":nitro", ":floor", ":thinking", "-v1:0"] {
        if let Some(head) = s.strip_suffix(suffix)
            && !head.is_empty()
        {
            s = head.to_string();
        }
    }
    for suffix in ["-latest", "-preview", "-exp"] {
        if let Some(head) = s.strip_suffix(suffix)
            && !head.is_empty()
        {
            s = head.to_string();
        }
    }
    let bytes = s.as_bytes();
    if bytes.len() > 9
        && bytes[bytes.len() - 9] == b'-'
        && bytes[bytes.len() - 8..].iter().all(u8::is_ascii_digit)
    {
        s.truncate(bytes.len() - 9);
    } else if bytes.len() > 11
        && bytes[bytes.len() - 11] == b'-'
        && bytes[bytes.len() - 10..bytes.len() - 6]
            .iter()
            .all(u8::is_ascii_digit)
        && bytes[bytes.len() - 6] == b'-'
        && bytes[bytes.len() - 5..bytes.len() - 3]
            .iter()
            .all(u8::is_ascii_digit)
        && bytes[bytes.len() - 3] == b'-'
        && bytes[bytes.len() - 2..].iter().all(u8::is_ascii_digit)
    {
        s.truncate(bytes.len() - 11);
    }
    s
}

/// 生成裸模型 ID 的有序查找候选列表（含 `.` ↔ `-` 互换及尾部渠道/日期标签剥离）。
pub fn bare_lookup_candidates(bare: &str) -> Vec<String> {
    let mut cands = Vec::new();
    let push_uniq = |list: &mut Vec<String>, val: String| {
        if !val.is_empty() && !list.iter().any(|x| x == &val) {
            list.push(val);
        }
    };
    push_uniq(&mut cands, bare.to_string());
    if let Some(v) = swap_version_sep(bare, b'.', b'-') {
        push_uniq(&mut cands, v);
    }
    if let Some(v) = swap_version_sep(bare, b'-', b'.') {
        push_uniq(&mut cands, v);
    }
    let stripped = strip_trailing_model_tags(bare);
    if stripped != bare {
        push_uniq(&mut cands, stripped.clone());
        if let Some(v) = swap_version_sep(&stripped, b'.', b'-') {
            push_uniq(&mut cands, v);
        }
        if let Some(v) = swap_version_sep(&stripped, b'-', b'.') {
            push_uniq(&mut cands, v);
        }
    }
    cands
}

/// 提取无版本同族键与数字版本元组（用于前向兼容同族继承）。
pub fn versionless_kin_and_version(bare: &str) -> Option<(String, Vec<u32>)> {
    let cleaned = strip_trailing_model_tags(bare);
    let mut kin_parts: Vec<&str> = Vec::new();
    let mut version: Vec<u32> = Vec::new();
    for tok in cleaned.split(['-', '_', '.']).filter(|t| !t.is_empty()) {
        if tok.bytes().all(|b| b.is_ascii_digit()) {
            if tok.len() <= 3
                && let Ok(n) = tok.parse::<u32>()
            {
                version.push(n);
            }
        } else {
            kin_parts.push(tok);
        }
    }
    if kin_parts.is_empty() || version.is_empty() {
        return None;
    }
    Some((kin_parts.join("-"), version))
}

/// 解析好的目录查找键集合。
pub struct ResolvedLookupKeys {
    pub full_lower: String,
    pub bare: String,
    pub cands: Vec<String>,
    pub explicit_vendor: Option<String>,
    pub vendor_keys: Vec<String>,
}

/// 为 `(provider_id, model_id)` 构造完整的目录查找键集合。
pub fn resolve_lookup_keys(provider_id: &str, model_id: &str) -> Option<ResolvedLookupKeys> {
    let full_lower = model_id.trim().to_ascii_lowercase();
    let bare = bare_model_id(model_id);
    if bare.is_empty() {
        return None;
    }
    let cands = bare_lookup_candidates(&bare);
    let mut raw_clean = full_lower.as_str();
    if raw_clean.starts_with('[')
        && let Some(end) = raw_clean.find(']')
    {
        let tail = raw_clean[end + 1..].trim();
        if !tail.is_empty() {
            raw_clean = tail;
        }
    }
    let segments: Vec<&str> = raw_clean.split('/').filter(|s| !s.is_empty()).collect();
    let explicit_vendor = (segments.len() >= 2).then(|| segments[segments.len() - 2].to_string());
    let mut makers: Vec<&'static str> = Vec::new();
    for m in [
        explicit_vendor.as_deref().and_then(normalize_maker_catalog),
        infer_maker_from_bare(&bare),
        normalize_maker_catalog(provider_id),
    ]
    .into_iter()
    .flatten()
    {
        if !makers.contains(&m) {
            makers.push(m);
        }
    }
    let vendor_keys = build_vendor_catalog_keys(explicit_vendor.as_deref(), &makers);
    Some(ResolvedLookupKeys {
        full_lower,
        bare,
        cands,
        explicit_vendor,
        vendor_keys,
    })
}
