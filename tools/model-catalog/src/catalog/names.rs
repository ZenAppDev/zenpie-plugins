//! 全目录名称索引。名称只允许同一型号的版本分隔符互换，不参与兄弟型号或去标签回退。

use std::collections::{BTreeMap, HashMap};

use crate::keys::{
    ResolvedLookupKeys, bare_model_id, normalize_provider_catalog_key, swap_version_sep,
    vendor_matches_target,
};

#[derive(Debug, Clone)]
struct ListedName {
    provider: String,
    vendor: Option<String>,
    name: String,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct NameIndex(HashMap<String, Vec<ListedName>>);

fn name_key(bare: &str) -> String {
    swap_version_sep(bare, b'.', b'-').unwrap_or_else(|| bare.to_string())
}

impl NameIndex {
    pub(super) fn insert(&mut self, provider: &str, id: &str, name: &str) {
        let bare = bare_model_id(id);
        // 聚合目录常加上 “Anthropic: ” 一类的厂商前缀。
        let name = name
            .split_once(": ")
            .filter(|(head, tail)| !head.is_empty() && head.len() <= 24 && !tail.trim().is_empty())
            .map_or(name, |(_, tail)| tail.trim());
        // models.dev 给别名加 “(latest)”；ID 自己没写 latest 时它不是名称的一部分。
        let name = name
            .strip_suffix("(latest)")
            .filter(|_| !bare.contains("latest"))
            .map_or(name, str::trim_end);
        if name.is_empty() || name == bare || name == id {
            return;
        }
        let vendor = id
            .rsplit_once('/')
            .and_then(|(head, _)| head.rsplit('/').next());
        self.0.entry(name_key(&bare)).or_default().push(ListedName {
            provider: provider.to_string(),
            vendor: vendor.map(str::to_string),
            name: name.to_string(),
        });
    }

    /// 原厂名优先，其次是当前供应商，再按全目录供应商票数选出最常用的拼法。
    pub(crate) fn lookup(&self, provider: &str, keys: &ResolvedLookupKeys) -> Option<&str> {
        let hits = self.0.get(&name_key(&keys.bare))?;
        let providers = normalize_provider_catalog_key(provider);
        let mut votes = BTreeMap::new();
        for hit in hits {
            if let Some(vendor) = hit.vendor.as_deref()
                && !vendor_matches_target(Some(vendor), keys)
            {
                continue;
            }
            let rank = if keys.vendor_keys.contains(&hit.provider) {
                2
            } else if providers.contains(&hit.provider) {
                1
            } else {
                0
            };
            let (priority, last, count) = votes.entry(hit.name.as_str()).or_insert((0, "", 0usize));
            *priority = (*priority).max(rank);
            // 输入按供应商有序；同一供应商的别名不重复计票。
            if *last != hit.provider {
                *last = &hit.provider;
                *count += 1;
            }
        }
        votes
            .into_iter()
            .max_by_key(|(_, (rank, _, count))| (*rank, *count))
            .map(|(name, _)| name)
    }
}
