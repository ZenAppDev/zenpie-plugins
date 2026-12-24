use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde_json::Value;
use zenpie_host::discovery::{
    OFFICIAL_INDEX_URL, OFFICIAL_SOURCE_ID, PluginDetailIndex, PluginReleaseVersion,
    REGISTRY_SCHEMA_VERSION, RegistryEntry, RegistryIndex, SlotDecl, Source, validate_download_url,
};
use zenpie_host::{Manifest, PluginKind, Version};

use crate::{PluginDir, REPOSITORY, arg_value, now_rfc3339};

fn official_source() -> Source {
    Source {
        id: OFFICIAL_SOURCE_ID.into(),
        name: "ZenPie Official Plugins @ ZenAppDev".into(),
        repository: REPOSITORY.into(),
        index_url: OFFICIAL_INDEX_URL.into(),
        enabled: true,
    }
}

fn manifest_slots(m: &Manifest) -> Vec<SlotDecl> {
    m.modules
        .iter()
        .map(|md| SlotDecl {
            slot: md.slot.as_str().to_string(),
            cardinality: format!("{:?}", md.cardinality).to_lowercase(),
        })
        .collect()
}

fn read_sha(dist: &Path, name: &str) -> Option<String> {
    let text = std::fs::read_to_string(dist.join(format!("{name}.sha256"))).ok()?;
    text.split_whitespace().next().map(str::to_string)
}

fn write_json_min(path: &Path, value: &impl serde::Serialize) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("创建目录 {}：{e}", parent.display()))?;
    }
    let bytes = serde_json::to_vec(value).map_err(|e| e.to_string())?;
    std::fs::write(path, bytes).map_err(|e| format!("写入 {}：{e}", path.display()))
}

fn copy_catalogs(root: &Path, out: &Path) -> Result<bool, String> {
    let src_dir = root.join("catalogs");
    let dst_dir = out.join("catalogs");
    std::fs::create_dir_all(&dst_dir).map_err(|e| e.to_string())?;
    let mut copied = false;
    if let Ok(entries) = std::fs::read_dir(&src_dir) {
        let mut files: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|x| x.to_str()) == Some("json"))
            .collect();
        files.sort();
        for src in files {
            let name = src.file_name().unwrap_or_default();
            let raw = std::fs::read(&src).map_err(|e| format!("读取 {}：{e}", src.display()))?;
            let min = match serde_json::from_slice::<Value>(&raw) {
                Ok(v) => serde_json::to_vec(&v).map_err(|e| e.to_string())?,
                Err(_) => raw,
            };
            std::fs::write(dst_dir.join(name), min).map_err(|e| e.to_string())?;
            copied = true;
        }
    }
    Ok(copied)
}

fn catalogs_differ(root: &Path, prev: &Path) -> bool {
    let src_dir = root.join("catalogs");
    let Ok(entries) = std::fs::read_dir(&src_dir) else {
        return false;
    };
    for path in entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|x| x.to_str()) == Some("json"))
    {
        let Some(name) = path.file_name() else {
            continue;
        };
        let Ok(raw) = std::fs::read(&path) else {
            return true;
        };
        let expected = match serde_json::from_slice::<Value>(&raw) {
            Ok(v) => serde_json::to_vec(&v).unwrap_or(raw),
            Err(_) => raw,
        };
        let prev_bytes = std::fs::read(prev.join("catalogs").join(name)).ok();
        if prev_bytes.as_deref() != Some(expected.as_slice()) {
            return true;
        }
    }
    false
}

fn icons_differ(list: &[PluginDir], prev: &Path) -> bool {
    for p in list {
        let src = p.dir.join("icon.svg");
        let dst = prev.join("icons").join(format!("{}.svg", p.manifest.id));
        match (std::fs::read(&src).ok(), std::fs::read(&dst).ok()) {
            (Some(a), Some(b)) if a == b => {}
            (None, None) => {}
            _ => return true,
        }
    }
    false
}

fn sort_versions_desc(versions: &mut [PluginReleaseVersion]) {
    versions.sort_by(|a, b| {
        let va = a.version.parse::<Version>().ok();
        let vb = b.version.parse::<Version>().ok();
        vb.cmp(&va).then_with(|| b.version.cmp(&a.version))
    });
}

fn read_prev_index(prev: &Path) -> Option<RegistryIndex> {
    let bytes = std::fs::read(prev.join("index.json")).ok()?;
    RegistryIndex::parse(&bytes, &official_source()).ok()
}

fn read_prev_detail(prev: &Path, id: &str) -> Option<PluginDetailIndex> {
    let bytes = std::fs::read(prev.join("plugins").join(format!("{id}.json"))).ok()?;
    PluginDetailIndex::parse(&bytes, &official_source(), id).ok()
}

fn entry_from_detail(
    p: &PluginDir,
    top: &PluginReleaseVersion,
    icon: Option<String>,
) -> RegistryEntry {
    RegistryEntry {
        id: p.manifest.id.clone(),
        name: p.manifest.name.clone(),
        description: p.manifest.description.clone(),
        license: top.license.clone(),
        path: p.rel.clone(),
        version: top.version.clone(),
        tag: top.tag.clone(),
        abi_version: top.abi_version.clone(),
        decl_version: top.decl_version.clone(),
        min_host_version: top.min_host_version.clone(),
        kind: top.kind,
        targets: top.targets.clone(),
        slots: top.slots.clone(),
        icon,
        detail: format!("plugins/{}.json", p.manifest.id),
        published_at: top.published_at.clone(),
        summary: top.summary.clone(),
        changelog_url: top.changelog_url.clone(),
        deprecated: top.deprecated.clone(),
        replaces: p.manifest.replaces.clone(),
    }
}

fn seed_from_v1(
    root: &Path,
    list: &[PluginDir],
    seed_path: &Path,
    out: &Path,
) -> Result<(), String> {
    let raw = std::fs::read(seed_path).map_err(|e| format!("读取 {}：{e}", seed_path.display()))?;
    let v1: Value = serde_json::from_slice(&raw).map_err(|e| format!("解析 v1 索引失败：{e}"))?;
    let dirs: BTreeMap<&str, &PluginDir> =
        list.iter().map(|p| (p.manifest.id.as_str(), p)).collect();
    let revision = v1["revision"].as_u64().unwrap_or(0);
    let updated_at = v1["updated_at"].as_str().unwrap_or_default().to_string();
    let plugins_arr = v1["plugins"]
        .as_array()
        .ok_or_else(|| "v1 索引缺少 plugins 数组".to_string())?;

    if out.exists() {
        std::fs::remove_dir_all(out).map_err(|e| e.to_string())?;
    }
    std::fs::create_dir_all(out.join("plugins")).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(out.join("icons")).map_err(|e| e.to_string())?;

    let mut entries = Vec::new();
    for item in plugins_arr {
        let id = item["id"].as_str().unwrap_or_default().to_string();
        if id.is_empty() {
            return Err("v1 索引条目缺少 id".into());
        }
        let kind = match item["kind"].as_str().unwrap_or("wasm") {
            "declarative" => PluginKind::Declarative,
            "rust-dylib" => PluginKind::RustDylib,
            _ => PluginKind::Wasm,
        };
        let slots: Vec<SlotDecl> = item["slots"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|s| {
                        Some(SlotDecl {
                            slot: s["slot"].as_str()?.to_string(),
                            cardinality: s["cardinality"].as_str()?.to_string(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let targets: Vec<String> = item["targets"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_else(|| vec!["*".into()]);
        let replaces: Vec<String> = item["replaces"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let rel_ver = PluginReleaseVersion {
            version: item["version"].as_str().unwrap_or_default().to_string(),
            tag: item["tag"].as_str().unwrap_or_default().to_string(),
            abi_version: item["abi_version"].as_str().unwrap_or("1.0").to_string(),
            decl_version: item["decl_version"].as_str().map(str::to_string),
            min_host_version: item["min_host_version"].as_str().map(str::to_string),
            kind,
            targets: targets.clone(),
            slots: slots.clone(),
            license: item["license"].as_str().map(str::to_string),
            download_url: item["download_url"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
            sha256: item["sha256"].as_str().unwrap_or_default().to_string(),
            published_at: item["published_at"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
            summary: item["summary"].as_str().map(str::to_string),
            changelog_url: item["changelog_url"].as_str().map(str::to_string),
            deprecated: item.get("deprecated").filter(|v| !v.is_null()).cloned(),
        };
        let detail = PluginDetailIndex {
            schema_version: REGISTRY_SCHEMA_VERSION,
            id: id.clone(),
            repository: REPOSITORY.into(),
            versions: vec![rel_ver.clone()],
        };
        write_json_min(&out.join("plugins").join(format!("{id}.json")), &detail)?;

        let icon = if let Some(pd) = dirs.get(id.as_str())
            && pd.dir.join("icon.svg").is_file()
        {
            std::fs::copy(
                pd.dir.join("icon.svg"),
                out.join("icons").join(format!("{id}.svg")),
            )
            .map_err(|e| format!("复制图标 {id}：{e}"))?;
            Some(format!("icons/{id}.svg"))
        } else {
            None
        };

        entries.push(RegistryEntry {
            id: id.clone(),
            name: item["name"].as_str().unwrap_or(&id).to_string(),
            description: item["description"].as_str().unwrap_or_default().to_string(),
            license: rel_ver.license,
            path: item["path"].as_str().unwrap_or_default().to_string(),
            version: rel_ver.version,
            tag: rel_ver.tag,
            abi_version: rel_ver.abi_version,
            decl_version: rel_ver.decl_version,
            min_host_version: rel_ver.min_host_version,
            kind,
            targets,
            slots,
            icon,
            detail: format!("plugins/{id}.json"),
            published_at: rel_ver.published_at,
            summary: rel_ver.summary,
            changelog_url: rel_ver.changelog_url,
            deprecated: rel_ver.deprecated,
            replaces,
        });
    }

    copy_catalogs(root, out)?;
    std::fs::write(out.join(".nojekyll"), b"").map_err(|e| e.to_string())?;
    let index = RegistryIndex {
        schema_version: REGISTRY_SCHEMA_VERSION,
        repository: REPOSITORY.into(),
        revision,
        updated_at,
        plugins: entries,
    };
    write_json_min(&out.join("index.json"), &index)?;
    println!(
        "seeded v2 registry revision {revision} ({} plugins) -> {}",
        index.plugins.len(),
        out.display()
    );
    Ok(())
}

pub fn build_registry(root: &Path, list: &[PluginDir], args: &[String]) -> Result<(), String> {
    let out_raw =
        arg_value(args, "--out").ok_or_else(|| "registry 命令需要 --out <dir>".to_string())?;
    let out = PathBuf::from(&out_raw);
    if let Some(seed) = arg_value(args, "--seed-v1") {
        return seed_from_v1(root, list, Path::new(&seed), &out);
    }

    let prev = arg_value(args, "--prev").map(PathBuf::from);
    let dist = arg_value(args, "--dist").map(PathBuf::from);
    let prev_index = prev.as_deref().and_then(read_prev_index);
    let prev_rev = prev_index.as_ref().map_or(0, |i| i.revision);
    let tag_override = arg_value(args, "--tag");
    let default_tag = tag_override
        .clone()
        .unwrap_or_else(|| format!("r{}", prev_rev + 1));
    let now = now_rfc3339();

    if out.exists() {
        std::fs::remove_dir_all(&out).map_err(|e| e.to_string())?;
    }
    std::fs::create_dir_all(out.join("plugins")).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(out.join("icons")).map_err(|e| e.to_string())?;

    let mut entries = Vec::new();
    let mut details_changed = false;

    for p in list {
        let m = &p.manifest;
        let prev_detail = prev.as_deref().and_then(|d| read_prev_detail(d, &m.id));
        let mut versions = prev_detail
            .as_ref()
            .map(|d| d.versions.clone())
            .unwrap_or_default();

        let archive_name = format!("{}-{}.zenpie-plugin", m.id, m.version);
        if let Some(dist_dir) = dist.as_deref()
            && let Some(sha) = read_sha(dist_dir, &archive_name)
        {
            let rel_ver = PluginReleaseVersion {
                version: m.version.clone(),
                tag: default_tag.clone(),
                abi_version: m.abi_version.clone(),
                decl_version: m.decl_version.clone(),
                min_host_version: m.min_host_version.clone(),
                kind: m.kind,
                targets: vec!["*".into()],
                slots: manifest_slots(m),
                license: m.license.clone(),
                download_url: format!(
                    "{REPOSITORY}/releases/download/{default_tag}/{archive_name}"
                ),
                sha256: sha,
                published_at: now.clone(),
                summary: None,
                changelog_url: Some(format!("{REPOSITORY}/releases/tag/{default_tag}")),
                deprecated: None,
            };
            if let Some(existing) = versions.iter_mut().find(|v| v.version == m.version) {
                if existing.sha256 != rel_ver.sha256 || existing.tag != rel_ver.tag {
                    *existing = rel_ver;
                    details_changed = true;
                }
            } else {
                versions.push(rel_ver);
                details_changed = true;
            }
        }

        if versions.is_empty() {
            continue;
        }
        sort_versions_desc(&mut versions);

        let icon_src = p.dir.join("icon.svg");
        let icon = if icon_src.is_file() {
            std::fs::copy(&icon_src, out.join("icons").join(format!("{}.svg", m.id)))
                .map_err(|e| format!("复制图标 {}：{e}", m.id))?;
            Some(format!("icons/{}.svg", m.id))
        } else {
            None
        };

        let detail = PluginDetailIndex {
            schema_version: REGISTRY_SCHEMA_VERSION,
            id: m.id.clone(),
            repository: REPOSITORY.into(),
            versions,
        };
        if prev_detail.as_ref() != Some(&detail) {
            details_changed = true;
        }
        write_json_min(&out.join("plugins").join(format!("{}.json", m.id)), &detail)?;
        entries.push(entry_from_detail(p, &detail.versions[0], icon));
    }

    copy_catalogs(root, &out)?;
    std::fs::write(out.join(".nojekyll"), b"").map_err(|e| e.to_string())?;

    let assets_changed = prev
        .as_deref()
        .is_some_and(|d| catalogs_differ(root, d) || icons_differ(list, d));
    let index_changed = prev_index.as_ref().is_none_or(|pi| pi.plugins != entries);
    let changed = details_changed || assets_changed || index_changed;
    let revision = prev_rev + u64::from(changed);
    let updated_at = if changed {
        now
    } else {
        prev_index
            .as_ref()
            .map(|i| i.updated_at.clone())
            .unwrap_or(now)
    };
    let index = RegistryIndex {
        schema_version: REGISTRY_SCHEMA_VERSION,
        repository: REPOSITORY.into(),
        revision,
        updated_at,
        plugins: entries,
    };
    write_json_min(&out.join("index.json"), &index)?;
    println!(
        "registry v2 revision {revision} ({} plugins, {}) -> {}",
        index.plugins.len(),
        if changed { "updated" } else { "unchanged" },
        out.display()
    );
    Ok(())
}

pub fn verify_registry(_root: &Path, list: &[PluginDir], args: &[String]) -> Result<(), String> {
    let reg_raw = arg_value(args, "--registry")
        .ok_or_else(|| "verify-registry 需要 --registry <dir>".to_string())?;
    let reg_dir = PathBuf::from(&reg_raw);
    let dist = arg_value(args, "--dist").map(PathBuf::from);
    let src = official_source();

    let mut errors = Vec::new();
    for required in [
        ".nojekyll",
        "catalogs/mcp-curated.json",
        "catalogs/skills-curated.json",
    ] {
        if !reg_dir.join(required).is_file() {
            errors.push(format!("缺少必需文件 {required}"));
        }
    }

    let index_bytes = std::fs::read(reg_dir.join("index.json"))
        .map_err(|e| format!("读取 index.json 失败：{e}"))?;
    let index = RegistryIndex::parse(&index_bytes, &src)
        .map_err(|e| format!("index.json 校验失败：{e}"))?;
    if index.repository != REPOSITORY {
        errors.push(format!("repository 必须为 {REPOSITORY}"));
    }

    let dirs: BTreeMap<&str, &PluginDir> =
        list.iter().map(|p| (p.manifest.id.as_str(), p)).collect();
    let replaced_ids: BTreeSet<&str> = list
        .iter()
        .flat_map(|p| p.manifest.replaces.iter().map(String::as_str))
        .collect();

    let mut details_by_id: BTreeMap<String, PluginDetailIndex> = BTreeMap::new();
    for entry in &index.plugins {
        let detail_path = reg_dir.join(&entry.detail);
        let detail_bytes = match std::fs::read(&detail_path) {
            Ok(b) => b,
            Err(e) => {
                errors.push(format!("{}: 读取 {} 失败：{e}", entry.id, entry.detail));
                continue;
            }
        };
        let detail = match PluginDetailIndex::parse(&detail_bytes, &src, &entry.id) {
            Ok(d) => d,
            Err(e) => {
                errors.push(format!("{}: 详情校验失败：{e}", entry.id));
                continue;
            }
        };

        let mut seen_vers = BTreeSet::new();
        let mut prev_parsed: Option<Version> = None;
        for v in &detail.versions {
            if !seen_vers.insert(v.version.as_str()) {
                errors.push(format!("{}: 详情包含重复版本 {}", entry.id, v.version));
            }
            if let Ok(cur) = v.version.parse::<Version>() {
                if let Some(prev_v) = prev_parsed
                    && cur > prev_v
                {
                    errors.push(format!("{}: versions 未按 SemVer 降序排列", entry.id));
                }
                prev_parsed = Some(cur);
            }
            if v.sha256.len() != 64
                || !v
                    .sha256
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            {
                errors.push(format!(
                    "{} {}: sha256 必须是 64 位小写十六进制",
                    entry.id, v.version
                ));
            }
            let expected_url = format!(
                "{REPOSITORY}/releases/download/{}/{}-{}.zenpie-plugin",
                v.tag, entry.id, v.version
            );
            if v.download_url != expected_url {
                errors.push(format!(
                    "{} {}: download_url 必须为 {expected_url}",
                    entry.id, v.version
                ));
            }
            if let Err(e) = validate_download_url(REPOSITORY, &v.tag, &v.download_url) {
                errors.push(format!(
                    "{} {}: download_url 非法：{e}",
                    entry.id, v.version
                ));
            }
        }

        let top = &detail.versions[0];
        if entry.version != top.version
            || entry.tag != top.tag
            || entry.abi_version != top.abi_version
            || entry.decl_version != top.decl_version
            || entry.min_host_version != top.min_host_version
            || entry.kind != top.kind
            || entry.targets != top.targets
            || entry.slots != top.slots
            || entry.license != top.license
            || entry.published_at != top.published_at
            || entry.changelog_url != top.changelog_url
        {
            errors.push(format!(
                "{}: index.json 顶层字段与 {} 最新版本不一致",
                entry.id, entry.detail
            ));
        }

        if let Some(icon_rel) = entry.icon.as_deref() {
            let icon_path = reg_dir.join(icon_rel);
            match std::fs::read(&icon_path) {
                Ok(b) if !b.is_empty() => {
                    if let Some(pd) = dirs.get(entry.id.as_str())
                        && (dist.is_some() || entry.version == pd.manifest.version)
                        && let Ok(repo_icon) = std::fs::read(pd.dir.join("icon.svg"))
                        && repo_icon != b
                    {
                        errors.push(format!("{}: {icon_rel} 与仓库 icon.svg 不一致", entry.id));
                    }
                }
                _ => errors.push(format!("{}: 缺少图标文件 {icon_rel}", entry.id)),
            }
        }

        let Some(pd) = dirs.get(entry.id.as_str()) else {
            if dist.is_none() && replaced_ids.contains(entry.id.as_str()) {
                continue;
            }
            errors.push(format!("{}: 仓库内没有对应插件目录", entry.id));
            continue;
        };
        let m = &pd.manifest;
        if entry.path != pd.rel {
            errors.push(format!("{}: path 与仓库目录不一致", entry.id));
        }
        if entry.version == m.version {
            if entry.abi_version != m.abi_version {
                errors.push(format!("{}: abi_version 与 plugin.toml 不一致", entry.id));
            }
            if entry.description != m.description {
                errors.push(format!("{}: description 与 plugin.toml 不一致", entry.id));
            }
            if entry.min_host_version != m.min_host_version {
                errors.push(format!(
                    "{}: min_host_version 与 plugin.toml 不一致",
                    entry.id
                ));
            }
            if entry.decl_version != m.decl_version {
                errors.push(format!("{}: decl_version 与 plugin.toml 不一致", entry.id));
            }
            if entry.license != m.license {
                errors.push(format!("{}: license 与 plugin.toml 不一致", entry.id));
            }
            if entry.slots != manifest_slots(m) {
                errors.push(format!("{}: slots 与 plugin.toml 不一致", entry.id));
            }
            if entry.replaces != m.replaces {
                errors.push(format!("{}: replaces 与 plugin.toml 不一致", entry.id));
            }
        }
        details_by_id.insert(entry.id.clone(), detail);
    }

    if let Some(dist_dir) = dist.as_deref()
        && let Ok(entries) = std::fs::read_dir(dist_dir)
    {
        for path in entries
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|x| x.to_str()) == Some("zenpie-plugin"))
        {
            let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let stem = file_name.trim_end_matches(".zenpie-plugin");
            let Some((id, ver)) = stem.rsplit_once('-') else {
                errors.push(format!("dist 文件名不合法：{file_name}"));
                continue;
            };
            let Some(detail) = details_by_id.get(id) else {
                errors.push(format!("dist 中的 {id} 未出现在 index.json"));
                continue;
            };
            let Some(entry_ver) = detail.versions.iter().find(|v| v.version == ver) else {
                errors.push(format!("dist 中的 {id} {ver} 未出现在 {}", id));
                continue;
            };
            match std::fs::read(&path) {
                Ok(bytes) => {
                    let actual = zenpie_host::package::sha256_hex(&bytes);
                    if actual != entry_ver.sha256 {
                        errors.push(format!(
                            "{id} {ver}: dist/{file_name} SHA-256 ({actual}) 与索引 ({}) 不一致",
                            entry_ver.sha256
                        ));
                    }
                }
                Err(e) => errors.push(format!("读取 dist/{file_name} 失败：{e}")),
            }
        }
    }

    if errors.is_empty() {
        println!(
            "ok    verify-registry       v2 registry revision {} ({} plugins)",
            index.revision,
            index.plugins.len()
        );
        Ok(())
    } else {
        Err(errors.join("\n"))
    }
}

pub fn unpublished(root: &Path, list: &[PluginDir], args: &[String]) -> Result<(), String> {
    let reg_raw = arg_value(args, "--registry")
        .ok_or_else(|| "unpublished 需要 --registry <dir>".to_string())?;
    let reg_dir = PathBuf::from(&reg_raw);
    let prev_index = read_prev_index(&reg_dir);
    let prev_rev = prev_index.as_ref().map_or(0, |i| i.revision);

    let mut new_ids = Vec::new();
    for p in list {
        if p.manifest.kind == PluginKind::Wasm && p.build_crate().is_none() {
            continue;
        }
        let has_version = read_prev_detail(&reg_dir, &p.manifest.id)
            .is_some_and(|d| d.versions.iter().any(|v| v.version == p.manifest.version));
        if !has_version {
            new_ids.push(p.manifest.id.clone());
        }
    }

    let has_unpublished = !new_ids.is_empty();
    let needs_registry_update =
        has_unpublished || catalogs_differ(root, &reg_dir) || icons_differ(list, &reg_dir);
    let next_revision = prev_rev + u64::from(needs_registry_update);
    let next_tag = format!("r{next_revision}");
    let csv = new_ids.join(",");

    let lines = format!(
        "HAS_UNPUBLISHED={has_unpublished}\nNEEDS_REGISTRY_UPDATE={needs_registry_update}\nNEW_PLUGIN_IDS={csv}\nNEXT_REVISION={next_revision}\nNEXT_TAG={next_tag}\n"
    );
    print!("{lines}");
    if let Some(out_path) = arg_value(args, "--github-output") {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&out_path)
            .map_err(|e| format!("写入 {out_path} 失败：{e}"))?;
        f.write_all(lines.as_bytes())
            .map_err(|e| format!("写入 {out_path} 失败：{e}"))?;
    }
    Ok(())
}
