//! `models.dev` 厂商与聚合器目录键映射、版本分隔符互换与无版本同族回退键推导。

use std::cmp::Ordering;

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
    "together",
    "fireworks-ai",
    "fireworks",
    "siliconflow",
    "siliconflow-cn",
    "poe",
    "abacus",
    "302ai",
    "aihubmix",
    "groq",
    "nebius",
    "nvidia",
    "modelscope",
    "baidu-qianfan",
    "tencent",
];

pub const MAJOR_AGGREGATOR_CATALOGS: &[&str] = &[
    "openrouter",
    "vercel",
    "cloudflare-ai-gateway",
    "opencode",
    "kilo",
    "nano-gpt",
];

pub use zenpie_plugins_kit::catalog::{bare_model_id, is_openai_o_series};

pub fn is_catalog_aggregator(plugin_id: &str, provider_id: &str) -> bool {
    let plugin_lower = plugin_id.trim().to_ascii_lowercase();
    let provider_lower = provider_id.trim().to_ascii_lowercase();
    let plugin_bare = plugin_lower
        .strip_prefix("provider-")
        .unwrap_or(&plugin_lower);
    let matches_agg = |id: &str| {
        id == "custom"
            || id == "copilot"
            || id.starts_with("copilot-")
            || AGGREGATOR_CATALOGS
                .iter()
                .any(|&agg| id == agg || id.starts_with(&format!("{agg}-")))
    };
    matches_agg(plugin_bare) || matches_agg(&provider_lower)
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
    if lower == "together" || lower.starts_with("together-") {
        push_uniq(&mut keys, "togetherai");
    }
    if lower == "fireworks" || lower.starts_with("fireworks-") {
        push_uniq(&mut keys, "fireworks-ai");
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

pub(crate) fn swap_version_sep(s: &str, from: u8, to: u8) -> Option<String> {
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

fn strip_single_trailing_tag(s: &str) -> Option<&str> {
    for suffix in [
        ":free",
        ":exacto",
        ":nitro",
        ":floor",
        ":thinking",
        ":extended",
        "-v1:0",
    ] {
        if let Some(head) = s.strip_suffix(suffix)
            && !head.is_empty()
        {
            return Some(head);
        }
    }
    for suffix in ["-latest", "-preview", "-exp"] {
        if let Some(head) = s.strip_suffix(suffix)
            && !head.is_empty()
        {
            return Some(head);
        }
    }
    let bytes = s.as_bytes();
    // `-YYYYMMDD`
    if bytes.len() > 9
        && bytes[bytes.len() - 9] == b'-'
        && bytes[bytes.len() - 8..].iter().all(u8::is_ascii_digit)
    {
        return Some(&s[..bytes.len() - 9]);
    }
    // `-YYYY-MM-DD`
    if bytes.len() > 11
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
        return Some(&s[..bytes.len() - 11]);
    }
    // `-YYMMDD` (23..=29)
    if bytes.len() > 7
        && bytes[bytes.len() - 7] == b'-'
        && bytes[bytes.len() - 6..].iter().all(u8::is_ascii_digit)
        && let (Ok(yy), Ok(mm), Ok(dd)) = (
            s[bytes.len() - 6..bytes.len() - 4].parse::<u8>(),
            s[bytes.len() - 4..bytes.len() - 2].parse::<u8>(),
            s[bytes.len() - 2..].parse::<u8>(),
        )
        && (23..=29).contains(&yy)
        && (1..=12).contains(&mm)
        && (1..=31).contains(&dd)
    {
        return Some(&s[..bytes.len() - 7]);
    }
    // `-MM-DD`
    if bytes.len() > 6
        && bytes[bytes.len() - 6] == b'-'
        && bytes[bytes.len() - 5..bytes.len() - 3]
            .iter()
            .all(u8::is_ascii_digit)
        && bytes[bytes.len() - 3] == b'-'
        && bytes[bytes.len() - 2..].iter().all(u8::is_ascii_digit)
        && let (Ok(mm), Ok(dd)) = (
            s[bytes.len() - 5..bytes.len() - 3].parse::<u8>(),
            s[bytes.len() - 2..].parse::<u8>(),
        )
        && (1..=12).contains(&mm)
        && (1..=31).contains(&dd)
    {
        return Some(&s[..bytes.len() - 6]);
    }
    // `-MMDD`
    if bytes.len() > 5
        && bytes[bytes.len() - 5] == b'-'
        && bytes[bytes.len() - 4..].iter().all(u8::is_ascii_digit)
        && let (Ok(mm), Ok(dd)) = (
            s[bytes.len() - 4..bytes.len() - 2].parse::<u8>(),
            s[bytes.len() - 2..].parse::<u8>(),
        )
        && (1..=12).contains(&mm)
        && (1..=31).contains(&dd)
    {
        return Some(&s[..bytes.len() - 5]);
    }
    None
}

pub(crate) fn strip_trailing_model_tags(bare: &str) -> String {
    let mut s = bare.to_string();
    if let Some((head, _)) = s.split_once('@')
        && !head.is_empty()
    {
        s = head.to_string();
    }
    while let Some(head) = strip_single_trailing_tag(&s) {
        s = head.to_string();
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

/// 语义化比较数字版本元组（末尾缺省分量视为 `0`，确保 `[4]` 与 `[4, 0]` 相等）。
pub fn cmp_version_tuple(a: &[u32], b: &[u32]) -> Ordering {
    let len = a.len().max(b.len());
    for i in 0..len {
        let av = a.get(i).copied().unwrap_or(0);
        let bv = b.get(i).copied().unwrap_or(0);
        match av.cmp(&bv) {
            Ordering::Equal => continue,
            non_eq => return non_eq,
        }
    }
    Ordering::Equal
}

fn split_prefixed_version_token(tok: &str, is_first: bool) -> Option<(&str, u32)> {
    // 单字母版本标记前缀：`v4`、`r1`、`m2`、`k2` 及首段 `o3`/`o4`
    let bytes = tok.as_bytes();
    if bytes.len() >= 2 && bytes.len() <= 4 && bytes[1..].iter().all(u8::is_ascii_digit) {
        let marker = bytes[0];
        if matches!(marker, b'v' | b'r' | b'm' | b'k') || (is_first && marker == b'o') {
            let num = tok[1..].parse::<u32>().ok()?;
            return Some((&tok[..1], num));
        }
    }
    // 紧贴版本号的知名家族前缀：`qwen3`、`llama4`、`gemma3`、`phi4`、`yi2`、`abab6`
    for prefix in ["qwen", "llama", "gemma", "phi", "yi", "abab"] {
        if let Some(rest) = tok.strip_prefix(prefix)
            && !rest.is_empty()
            && rest.len() <= 2
            && rest.bytes().all(|b| b.is_ascii_digit())
            && let Ok(num) = rest.parse::<u32>()
        {
            return Some((prefix, num));
        }
    }
    None
}

/// 提取无版本同族键与数字版本元组（兼容 `v4`/`v4.1`、`m2.5`、`k3`、`qwen3.5`、`o4` 等字母前缀版本）。
pub fn versionless_kin_and_version(bare: &str) -> Option<(String, Vec<u32>)> {
    let cleaned = strip_trailing_model_tags(bare);
    let mut kin_parts: Vec<&str> = Vec::new();
    let mut version: Vec<u32> = Vec::new();
    for (idx, tok) in cleaned
        .split(['-', '_', '.'])
        .filter(|t| !t.is_empty())
        .enumerate()
    {
        if tok.bytes().all(|b| b.is_ascii_digit()) {
            if tok.len() <= 3
                && let Ok(n) = tok.parse::<u32>()
            {
                version.push(n);
            }
        } else if let Some((prefix, num)) = split_prefixed_version_token(tok, idx == 0) {
            kin_parts.push(prefix);
            version.push(num);
        } else {
            kin_parts.push(tok);
        }
    }
    if kin_parts.is_empty() || version.is_empty() {
        return None;
    }
    if version.len() == 1 {
        version.push(0);
    }
    Some((kin_parts.join("-"), version))
}

/// 从精确同族键中剥离尾部档位/变体后缀，得到可用于次级同家族回退的基础家族键。
///
/// 例如 `"deepseek-v-flash"` → `Some("deepseek-v")`，`"gpt-mini"` → `Some("gpt")`，
/// `"gemini-flash-lite"` → `Some("gemini")`。保留 Anthropic `opus`/`sonnet`/`haiku` 梯队边界。
pub fn base_family_from_kin(exact_kin: &str) -> Option<String> {
    let mut parts: Vec<&str> = exact_kin.split('-').filter(|t| !t.is_empty()).collect();
    let orig_len = parts.len();
    while parts.len() > 1 {
        let last = *parts.last()?;
        let is_variant_suffix = matches!(
            last,
            "flash"
                | "lite"
                | "mini"
                | "nano"
                | "pro"
                | "max"
                | "turbo"
                | "air"
                | "plus"
                | "ultra"
                | "fast"
                | "light"
                | "small"
                | "medium"
                | "large"
                | "high"
                | "low"
                | "preview"
                | "exp"
                | "beta"
                | "alpha"
                | "terminus"
                | "speciale"
                | "distill"
                | "open"
                | "spark"
                | "codex"
        );
        if is_variant_suffix {
            parts.pop();
        } else {
            break;
        }
    }
    (parts.len() < orig_len && !parts.is_empty()).then(|| parts.join("-"))
}

/// 从模型 ID 中提取显式 `<vendor>/` 命名空间前缀（若存在）。
pub fn explicit_vendor_of(model_id: &str) -> Option<String> {
    let lower = model_id.trim().to_ascii_lowercase();
    let mut raw_clean = lower.as_str();
    if raw_clean.starts_with('[')
        && let Some(end) = raw_clean.find(']')
    {
        let tail = raw_clean[end + 1..].trim();
        if !tail.is_empty() {
            raw_clean = tail;
        }
    }
    let segments: Vec<&str> = raw_clean.split('/').filter(|s| !s.is_empty()).collect();
    (segments.len() >= 2).then(|| segments[segments.len() - 2].to_string())
}

/// 判断目录条目的 `<vendor>/` 命名空间是否与目标查找键属于同一厂商/maker。
pub fn vendor_matches_target(entry_head: Option<&str>, keys: &ResolvedLookupKeys) -> bool {
    let Some(eh) = entry_head else {
        return false;
    };
    let entry_maker = normalize_maker_catalog(eh);
    if let Some(ev) = keys.explicit_vendor.as_deref() {
        if eh == ev {
            return true;
        }
        return entry_maker.is_some() && entry_maker == normalize_maker_catalog(ev);
    }
    if keys.vendor_keys.is_empty() {
        return true;
    }
    if keys.vendor_keys.iter().any(|vk| vk == eh) {
        return true;
    }
    entry_maker.is_some_and(|em| {
        keys.vendor_keys
            .iter()
            .any(|vk| normalize_maker_catalog(vk) == Some(em))
    })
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
