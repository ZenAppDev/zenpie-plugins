//! 插件仓工具链：
//!
//! ```text
//! cargo xtask build [--only id1,id2]             # 编译全部（或指定）插件为 Core Wasm
//! cargo xtask lint-gate                          # Rust 静态门禁（零 mod.rs / 零 #[allow] / 零 dead_code）与黄页清单校验
//! cargo xtask check [--only id1,id2]             # 静态门禁 + 全量 Stage 0 清单校验 + 全部（或指定）Stage 4 wasmi 校验
//! cargo xtask pack [--out dist] [--only id1,id2] # 确定性 .zenpie-plugin + .sha256
//! cargo xtask affected [--since <rev>]           # 按 Git 改动计算增量测试包与 Wasm 插件列表
//! cargo xtask registry [--dist dist] [--reset-revision] # 重建 registry.json（只有变化才递增 revision）
//! cargo xtask verify-registry [--dist dist]      # 断言 registry.json 与仓库清单及 dist 一致
//! cargo xtask new <slot> <id>                    # 创建新插件脚手架（provider / agent / middleware / observer / tools）
//! ```
//!
//! 规则全部复用主仓 `zenpie-host`（Manifest 校验、Core Wasm ABI 校验、打包），插件仓不另写一套。

mod changed;
mod lint_gate;
mod scaffold;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use serde_json::{Value, json};
use zenpie_host::wasm::WasmRuntime;
use zenpie_host::{HostPolicy, Manifest, PluginKind};

const REPOSITORY: &str = "https://github.com/ZenAppDev/zenpie-plugins";
const CATEGORIES: [&str; 6] = [
    "core",
    "providers",
    "agents",
    "middleware",
    "observers",
    "tools",
];

/// 按插件 ID / 槽位设定的未压缩 `plugin.wasm` 体积预算上限（字节）。
fn wasm_size_budget_bytes(manifest: &Manifest) -> u64 {
    match manifest.id.as_str() {
        // regex + AES-GCM-SIV + HMAC
        "middleware-redact" => 1_280_000,
        // 四协议全量流式编解码 + 声明式遥测规则 + 路由特征检测（opt-level = "z"）
        "protocol-bridge" => 1_450_000,
        // 多源 MCP 黄页 + 混合 WebSearch + 远程 MCP 代理
        "mcp-hub" => 580_000,
        // 本地请求追踪 + 8 分区上下文校准 + 7 项查询动作 + zenpie-decl 1.1 UI
        "observer-usage" => 380_000,
        _ => match manifest.primary_slot().map(|s| s.as_str()) {
            Some("agent") => 220_000,
            Some("observer") => 300_000,
            Some("router" | "skills") => 360_000,
            _ => 420_000,
        },
    }
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
}

/// 一个插件目录。
struct PluginDir {
    rel: String,
    dir: PathBuf,
    manifest: Manifest,
    crate_name: Option<String>,
}

fn plugins() -> Result<Vec<PluginDir>, String> {
    let mut out = Vec::new();
    for cat in CATEGORIES {
        let Ok(entries) = std::fs::read_dir(root().join(cat)) else {
            continue;
        };
        let mut dirs: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.join("plugin.toml").is_file())
            .collect();
        dirs.sort();
        for dir in dirs {
            let text =
                std::fs::read_to_string(dir.join("plugin.toml")).map_err(|e| e.to_string())?;
            let manifest = Manifest::parse(&text).map_err(|e| format!("{}: {e}", dir.display()))?;
            let crate_name = std::fs::read_to_string(dir.join("Cargo.toml"))
                .ok()
                .and_then(|t| {
                    t.lines().find_map(|l| {
                        l.strip_prefix("name = ")
                            .map(|n| n.trim_matches('"').to_string())
                    })
                });
            let rel = format!(
                "{cat}/{}",
                dir.file_name().and_then(|n| n.to_str()).unwrap_or_default()
            );
            out.push(PluginDir {
                rel,
                dir,
                manifest,
                crate_name,
            });
        }
    }
    Ok(out)
}

fn arg_value(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1).cloned())
}

fn has_flag(args: &[String], name: &str) -> bool {
    args.iter().any(|a| a == name)
}

/// 可复现构建：把本机路径（仓库、cargo 缓存、主仓 SDK）从产物里的 panic 位置信息中抹掉。
fn remap_flags() -> String {
    let mut flags = vec!["-C link-arg=-zstack-size=262144".to_string()];
    let canon = |p: PathBuf| std::fs::canonicalize(&p).unwrap_or(p).display().to_string();
    flags.push(format!(
        "--remap-path-prefix={}=/zenpie-plugins",
        canon(root())
    ));
    let cargo_home = std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cargo")));
    if let Some(h) = cargo_home {
        flags.push(format!("--remap-path-prefix={}=/cargo", canon(h)));
    }
    if let Some(sdk) = std::env::var_os("ZENPIE_SDK_DIR") {
        flags.push(format!(
            "--remap-path-prefix={}=/zenpie",
            canon(PathBuf::from(sdk))
        ));
    }
    flags.join(" ")
}

/// 解析可选 `--only id1,id2` 过滤参数：`None` 表示全量，`Some(set)` 表示仅限集合中的插件 ID（可为空集合）。
fn parse_only_filter(
    args: &[String],
    list: &[PluginDir],
) -> Result<Option<BTreeSet<String>>, String> {
    let Some(raw) = arg_value(args, "--only") else {
        return Ok(None);
    };
    let known: BTreeSet<&str> = list.iter().map(|p| p.manifest.id.as_str()).collect();
    let mut set = BTreeSet::new();
    for item in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        if !known.contains(item) {
            return Err(format!("--only 包含未知插件 ID `{item}`"));
        }
        set.insert(item.to_string());
    }
    Ok(Some(set))
}

fn build(args: &[String]) -> Result<(), String> {
    let list = plugins()?;
    let only = parse_only_filter(args, &list)?;
    let selected: Vec<&PluginDir> = list
        .iter()
        .filter(|p| {
            p.crate_name.is_some() && only.as_ref().is_none_or(|set| set.contains(&p.manifest.id))
        })
        .collect();
    if selected.is_empty() {
        println!("skip  build                  本次无需要编译的 Core Wasm 插件");
        return Ok(());
    }

    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let mut cmd = Command::new(&cargo);
    cmd.current_dir(root())
        .args(["build", "--release", "--target", "wasm32-unknown-unknown"])
        .env("RUSTFLAGS", remap_flags())
        .env_remove("CARGO_ENCODED_RUSTFLAGS");
    // 透传 --config（本地联调时覆盖 SDK 路径）
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--config" && i + 1 < args.len() {
            cmd.args(["--config", &args[i + 1]]);
            i += 1;
        }
        i += 1;
    }
    for p in &selected {
        if let Some(c) = &p.crate_name {
            cmd.args(["-p", c]);
        }
    }
    let status = cmd.status().map_err(|e| e.to_string())?;
    if !status.success() {
        return Err("插件编译失败".into());
    }
    let target_dir = std::env::var_os("CARGO_TARGET_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| root().join("target"));
    let release_dir = target_dir.join("wasm32-unknown-unknown/release");
    for p in &selected {
        let Some(c) = &p.crate_name else { continue };
        let wasm = release_dir.join(format!("{}.wasm", c.replace('-', "_")));
        std::fs::copy(&wasm, p.dir.join("plugin.wasm"))
            .map_err(|e| format!("复制 {}：{e}", wasm.display()))?;
        println!(
            "built {:<22} {} bytes",
            p.manifest.id,
            std::fs::metadata(p.dir.join("plugin.wasm")).map_or(0, |m| m.len())
        );
    }
    Ok(())
}

fn run_lint_gate() -> Result<(), String> {
    let repo = root();
    let rs_count = lint_gate::check_rust_gate(&repo)?;
    println!(
        "ok    lint-gate             Rust 静态门禁通过（检查 {rs_count} 个 .rs 文件，0 mod.rs，0 allow/dead_code）"
    );
    let crate_count = lint_gate::check_workspace_lints_inherited(&repo)?;
    println!(
        "ok    workspace-lints       所有工作区 crate 均继承 [lints] workspace = true（检查 {crate_count} 个 Cargo.toml）"
    );
    let (file_count, max_lines) = lint_gate::check_file_line_limits(&repo)?;
    println!(
        "ok    line-limit            单文件行数门禁通过（检查 {file_count} 个文件，最大 {max_lines} / {} 行）",
        lint_gate::MAX_FILE_LINES
    );
    let catalog_count = lint_gate::check_mcp_curated_catalog(&repo)?;
    println!("ok    mcp-curated.json      校验通过（{catalog_count} 个精选 MCP 服务）");
    let skills_count = lint_gate::check_skills_curated_catalog(&repo)?;
    println!("ok    skills-curated.json   校验通过（{skills_count} 个精选 Skills）");
    Ok(())
}

fn check(args: &[String]) -> Result<(), String> {
    run_lint_gate()?;

    let list = plugins()?;
    let only = parse_only_filter(args, &list)?;
    let mut ids = BTreeMap::new();
    let rt = WasmRuntime::default();
    let mut errors = Vec::new();
    for p in &list {
        if let Some(prev) = ids.insert(p.manifest.id.clone(), p.rel.clone()) {
            errors.push(format!("id {} 在 {prev} 与 {} 重复", p.manifest.id, p.rel));
        }
        if let Err(e) = p.manifest.validate(&HostPolicy::default()) {
            errors.push(format!("{}: {e}", p.rel));
            continue;
        }
        if p.manifest
            .license
            .as_deref()
            .is_none_or(|l| l.trim().is_empty())
        {
            errors.push(format!("{}: plugin.toml 缺少 license 字段", p.rel));
        }
        let expected_cat = match p.manifest.primary_slot().map(|s| s.as_str()) {
            Some("router" | "mcp" | "skills" | "protocol") => "core",
            Some("provider") => "providers",
            Some("agent") => "agents",
            Some("middleware") => "middleware",
            Some("observer") => "observers",
            _ => "tools",
        };
        if !p.rel.starts_with(expected_cat) {
            errors.push(format!("{}: 槽位应放在 {expected_cat}/ 下", p.rel));
        }
        if let Err(e) = check_icon(&p.dir, &p.manifest) {
            errors.push(format!("{}: {e}", p.rel));
        }
        if p.manifest.kind == PluginKind::Wasm && p.crate_name.is_none() {
            println!(
                "skip  {:<22} 尚无实现代码（无 Cargo.toml），只校验清单",
                p.manifest.id
            );
            continue;
        }
        if let Some(set) = &only
            && !set.contains(&p.manifest.id)
        {
            continue;
        }
        if p.manifest.kind == PluginKind::Wasm {
            match std::fs::read(p.dir.join("plugin.wasm")) {
                Ok(bytes) => {
                    let budget = wasm_size_budget_bytes(&p.manifest);
                    if bytes.len() as u64 > budget {
                        errors.push(format!(
                            "{}: plugin.wasm {} 字节超过体积预算 {budget} 字节",
                            p.rel,
                            bytes.len()
                        ));
                    }
                    let started = std::time::Instant::now();
                    match rt.compile(&bytes, &p.manifest) {
                        Ok(m) => {
                            let elapsed = started.elapsed();
                            println!(
                                "ok    {:<22} Stage 4 通过（{} / {} 字节，编译 {:?}）",
                                p.manifest.id,
                                m.size(),
                                budget,
                                elapsed
                            );
                        }
                        Err(e) => errors.push(format!("{}: Stage 4 [{}] {e}", p.rel, e.code())),
                    }
                }
                Err(_) => errors.push(format!(
                    "{}: 缺少 plugin.wasm（先运行 cargo xtask build）",
                    p.rel
                )),
            }
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("\n"))
    }
}

/// 图标守门（03-plugin-abi.md §6.1）：`<= 32 KB`、SVG 根元素、无脚本 / 事件属性 / 外链，且存在 `icon.svg` 时 `[ui]` 必须声明 `icon = "icon.svg"`。
fn check_icon(dir: &Path, manifest: &Manifest) -> Result<(), String> {
    let path = dir.join("icon.svg");
    let Ok(raw) = std::fs::read(&path) else {
        return Ok(());
    };
    if manifest.ui.as_ref().map(|u| u.icon.as_str()) != Some("icon.svg") {
        return Err("目录存在 icon.svg，但 plugin.toml 的 [ui] 未声明 icon = \"icon.svg\"".into());
    }
    if raw.len() > 32 * 1024 {
        return Err(format!("icon.svg {} 字节超过 32 KB", raw.len()));
    }
    let text = String::from_utf8(raw).map_err(|_| "icon.svg 不是 UTF-8".to_string())?;
    let lower = text.to_ascii_lowercase();
    if !lower.contains("<svg") {
        return Err("icon.svg 缺少 <svg> 根元素".into());
    }
    for bad in [
        "<script",
        "javascript:",
        "<foreignobject",
        " onload=",
        " onclick=",
        "href=\"http",
        "href='http",
    ] {
        if lower.contains(bad) {
            return Err(format!("icon.svg 含有不允许的内容 `{bad}`"));
        }
    }
    Ok(())
}

fn pack(args: &[String]) -> Result<(), String> {
    let list = plugins()?;
    let only = parse_only_filter(args, &list)?;
    let out = root().join(arg_value(args, "--out").unwrap_or_else(|| "dist".into()));
    std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;
    for p in list {
        if let Some(set) = &only
            && !set.contains(&p.manifest.id)
        {
            continue;
        }
        if p.manifest.kind == PluginKind::Wasm
            && (p.crate_name.is_none() || !p.dir.join("plugin.wasm").is_file())
        {
            println!("skip  {:<22} 尚无 plugin.wasm", p.manifest.id);
            continue;
        }
        let (bytes, sha) =
            zenpie_host::package::pack(&p.dir).map_err(|e| format!("{}: {e}", p.rel))?;
        let name = format!("{}-{}.zenpie-plugin", p.manifest.id, p.manifest.version);
        std::fs::write(out.join(&name), &bytes).map_err(|e| e.to_string())?;
        std::fs::write(
            out.join(format!("{name}.sha256")),
            format!("{sha}  {name}\n"),
        )
        .map_err(|e| e.to_string())?;
        println!(
            "pack  {:<22} {sha}  {name} ({} bytes)",
            p.manifest.id,
            bytes.len()
        );
    }
    Ok(())
}

/// 按 `--since <rev>` 输出受影响的 Rust crate 与 Core Wasm 插件列表；传 `--github-env <path>` 时一并写入环境变量。
fn affected(args: &[String]) -> Result<(), String> {
    let list = plugins()?;
    let plan = match arg_value(args, "--since")
        .and_then(|rev| changed::git_changed_files_since(&root(), &rev))
    {
        Some(files) => {
            println!("changed files ({}): {}", files.len(), files.join(", "));
            changed::compute_affected(&files, &list)
        }
        None => changed::AffectedPlan {
            full_workspace: true,
            rust_packages: Vec::new(),
            wasm_plugin_ids: Vec::new(),
        },
    };
    let scope = if plan.full_workspace {
        "full"
    } else {
        "incremental"
    };
    let pkg_args = plan
        .rust_packages
        .iter()
        .map(|p| format!("-p {p}"))
        .collect::<Vec<_>>()
        .join(" ");
    let wasm_csv = plan.wasm_plugin_ids.join(",");
    println!("scope={scope}");
    println!("rust_packages={}", plan.rust_packages.join(","));
    println!("wasm_plugins={wasm_csv}");
    if let Some(env_path) = arg_value(args, "--github-env") {
        let content =
            format!("BUILD_SCOPE={scope}\nRUST_PKG_ARGS={pkg_args}\nWASM_ONLY_IDS={wasm_csv}\n");
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&env_path)
            .map_err(|e| format!("写入 {env_path} 失败：{e}"))?;
        f.write_all(content.as_bytes())
            .map_err(|e| format!("写入 {env_path} 失败：{e}"))?;
    }
    Ok(())
}

/// RFC 3339 UTC 当前时间（复用 `zenpie-plugins-kit`）。
fn now_rfc3339() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs()) as i64;
    zenpie_plugins_kit::format_unix_secs_rfc3339(secs)
}

fn read_sha(dist: &Path, name: &str) -> Option<String> {
    let text = std::fs::read_to_string(dist.join(format!("{name}.sha256"))).ok()?;
    text.split_whitespace().next().map(str::to_string)
}

fn manifest_slots_json(m: &Manifest) -> Vec<Value> {
    m.modules
        .iter()
        .map(|md| {
            json!({
                "slot": md.slot.as_str(),
                "cardinality": format!("{:?}", md.cardinality).to_lowercase()
            })
        })
        .collect()
}

fn registry_entry(p: &PluginDir, sha: &str, previous: Option<&Value>, now: &str) -> Value {
    let m = &p.manifest;
    let tag = format!("{}-v{}", m.id, m.version);
    let file = format!("{}-{}.zenpie-plugin", m.id, m.version);
    let unchanged = previous
        .is_some_and(|prev| prev["version"] == json!(m.version) && prev["sha256"] == json!(sha));
    let published_at = if unchanged {
        previous
            .and_then(|v| v["published_at"].as_str())
            .unwrap_or(now)
            .to_string()
    } else {
        now.to_string()
    };
    let mut entry = json!({
        "id": m.id,
        "name": m.name,
        "description": m.description,
        "path": p.rel,
        "version": m.version,
        "tag": tag,
        "abi_version": m.abi_version,
        "kind": match m.kind { PluginKind::Declarative => "declarative", PluginKind::Wasm => "wasm", PluginKind::RustDylib => "rust-dylib" },
        "targets": ["*"],
        "slots": manifest_slots_json(m),
        "download_url": format!("{REPOSITORY}/releases/download/{tag}/{file}"),
        "sha256": sha,
        "published_at": published_at,
        "changelog_url": format!("{REPOSITORY}/releases/tag/{tag}"),
    });
    if let Some(l) = &m.license {
        entry["license"] = json!(l);
    }
    if let Some(d) = &m.decl_version {
        entry["decl_version"] = json!(d);
    }
    if let Some(h) = &m.min_host_version {
        entry["min_host_version"] = json!(h);
    }
    if !m.replaces.is_empty() {
        entry["replaces"] = json!(m.replaces);
    }
    entry
}

fn registry(args: &[String]) -> Result<(), String> {
    let dist = root().join(arg_value(args, "--dist").unwrap_or_else(|| "dist".into()));
    let reset_revision = has_flag(args, "--reset-revision");
    let path = root().join("registry.json");
    let old: Value = if reset_revision {
        Value::Null
    } else {
        std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or(Value::Null)
    };
    let old_plugins: BTreeMap<String, Value> = old["plugins"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|p| Some((p["id"].as_str()?.to_string(), p.clone())))
                .collect()
        })
        .unwrap_or_default();
    let now = now_rfc3339();
    let mut entries = Vec::new();
    for p in plugins()? {
        let name = format!("{}-{}.zenpie-plugin", p.manifest.id, p.manifest.version);
        let Some(sha) = read_sha(&dist, &name) else {
            // 尚未打包（例如还没有实现代码的插件）：沿用旧条目
            if let Some(prev) = old_plugins
                .get(&p.manifest.id)
                .filter(|v| v["sha256"].is_string())
            {
                entries.push(prev.clone());
            }
            continue;
        };
        entries.push(registry_entry(
            &p,
            &sha,
            old_plugins.get(&p.manifest.id),
            &now,
        ));
    }
    let changed =
        reset_revision || old["plugins"] != json!(entries) || old["schema_version"] != json!(1);
    let revision = if reset_revision {
        1
    } else {
        old["revision"].as_u64().unwrap_or(0) + u64::from(changed)
    };
    let index = json!({
        "schema_version": 1,
        "repository": REPOSITORY,
        "revision": revision,
        "updated_at": if changed { now } else { old["updated_at"].as_str().unwrap_or_default().to_string() },
        "plugins": entries,
    });
    std::fs::write(
        &path,
        format!(
            "{}\n",
            serde_json::to_string_pretty(&index).map_err(|e| e.to_string())?
        ),
    )
    .map_err(|e| e.to_string())?;
    println!(
        "registry.json revision {revision}{}",
        if changed {
            "（已更新）"
        } else {
            "（无变化）"
        }
    );
    Ok(())
}

/// 校验 `registry.json`：Schema 完整、每个条目与仓库内 `plugin.toml` 的元数据一致，
/// `download_url` 严格属于本仓 Release 且与 tag 对应；给了 `--dist` 时再核对归档 SHA-256。
fn verify_registry(args: &[String]) -> Result<(), String> {
    let index: Value = serde_json::from_slice(
        &std::fs::read(root().join("registry.json")).map_err(|e| e.to_string())?,
    )
    .map_err(|e| format!("registry.json 不是合法 JSON：{e}"))?;
    let dirs: BTreeMap<String, PluginDir> = plugins()?
        .into_iter()
        .map(|p| (p.manifest.id.clone(), p))
        .collect();
    let dist = arg_value(args, "--dist").map(|d| root().join(d));
    let count = verify_registry_value(&index, &dirs, dist.as_deref())?;
    println!("registry.json 校验通过（{count} 个条目）");
    Ok(())
}

fn verify_registry_value(
    index: &Value,
    dirs: &BTreeMap<String, PluginDir>,
    dist: Option<&Path>,
) -> Result<usize, String> {
    let mut errors = Vec::new();
    if index["schema_version"] != json!(1) {
        errors.push("schema_version 必须为 1".to_string());
    }
    if index["repository"] != json!(REPOSITORY) {
        errors.push(format!("repository 必须为 {REPOSITORY}"));
    }
    if !index["revision"].is_u64() || !index["updated_at"].is_string() {
        errors.push("缺少 revision / updated_at".into());
    }
    let replaced_ids: BTreeSet<&str> = dirs
        .values()
        .flat_map(|p| p.manifest.replaces.iter().map(String::as_str))
        .collect();
    let mut seen = BTreeSet::new();
    for e in index["plugins"].as_array().cloned().unwrap_or_default() {
        let id = e["id"].as_str().unwrap_or_default().to_string();
        if !seen.insert(id.clone()) {
            errors.push(format!("{id}: 重复条目"));
        }
        for f in [
            "id",
            "name",
            "description",
            "path",
            "version",
            "tag",
            "abi_version",
            "kind",
            "download_url",
            "sha256",
            "published_at",
        ] {
            if !e[f].is_string() {
                errors.push(format!("{id}: 缺少字段 {f}"));
            }
        }
        if let Some(rep) = e.get("replaces")
            && !rep
                .as_array()
                .is_some_and(|arr| !arr.is_empty() && arr.iter().all(Value::is_string))
        {
            errors.push(format!("{id}: replaces 必须是非空字符串数组"));
        }
        let sha = e["sha256"].as_str().unwrap_or_default();
        if sha.len() != 64
            || !sha
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            errors.push(format!("{id}: sha256 必须是 64 位小写十六进制"));
        }
        let Some(p) = dirs.get(&id) else {
            // 发版前 PR 校验（未传 --dist）允许 registry.json 保留已被仓库内插件 replaces 替代的旧条目；
            // 正式发版校验（传 --dist）必须与仓库目录严格一致。
            if dist.is_none() && replaced_ids.contains(id.as_str()) {
                continue;
            }
            errors.push(format!("{id}: 仓库内没有对应插件目录"));
            continue;
        };
        let m = &p.manifest;
        let tag = format!("{}-v{}", m.id, m.version);
        let expect_url = format!(
            "{REPOSITORY}/releases/download/{tag}/{}-{}.zenpie-plugin",
            m.id, m.version
        );
        if e["path"] != json!(p.rel) {
            errors.push(format!("{id}: path 与仓库目录不一致"));
        }
        // 版本可以落后于仓库（尚未发版），同版本时全量关键元数据必须与 plugin.toml 一致。
        if e["version"] == json!(m.version) {
            if e["tag"] != json!(tag) || e["download_url"] != json!(expect_url) {
                errors.push(format!("{id}: tag / download_url 必须是 {expect_url}"));
            }
            if e["abi_version"] != json!(m.abi_version) {
                errors.push(format!("{id}: abi_version 与 plugin.toml 不一致"));
            }
            if e["description"] != json!(m.description) {
                errors.push(format!("{id}: description 与 plugin.toml 不一致"));
            }
            if e.get("min_host_version").and_then(Value::as_str) != m.min_host_version.as_deref() {
                errors.push(format!("{id}: min_host_version 与 plugin.toml 不一致"));
            }
            if e.get("decl_version").and_then(Value::as_str) != m.decl_version.as_deref() {
                errors.push(format!("{id}: decl_version 与 plugin.toml 不一致"));
            }
            if e.get("license").and_then(Value::as_str) != m.license.as_deref() {
                errors.push(format!("{id}: license 与 plugin.toml 不一致"));
            }
            if e["slots"] != json!(manifest_slots_json(m)) {
                errors.push(format!("{id}: slots 与 plugin.toml 不一致"));
            }
            let entry_replaces: Vec<String> = e
                .get("replaces")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            if entry_replaces != m.replaces {
                errors.push(format!("{id}: replaces 与 plugin.toml 不一致"));
            }
        }
        if let Some(d) = dist
            && e["version"] == json!(m.version)
        {
            let name = format!("{}-{}.zenpie-plugin", m.id, m.version);
            match std::fs::read(d.join(&name)) {
                Ok(bytes) if zenpie_host::package::sha256_hex(&bytes) == sha => {}
                Ok(_) => errors.push(format!(
                    "{id}: dist/{name} 的 SHA-256 与 registry.json 不一致"
                )),
                Err(_) => errors.push(format!("{id}: dist 中缺少 {name}")),
            }
        }
    }
    if errors.is_empty() {
        Ok(seen.len())
    } else {
        Err(errors.join("\n"))
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let rest = args.get(1..).map(<[String]>::to_vec).unwrap_or_default();
    let result = match args.first().map(String::as_str) {
        Some("build") => build(&rest),
        Some("lint-gate") => run_lint_gate(),
        Some("check") => check(&rest),
        Some("pack") => pack(&rest),
        Some("affected") => affected(&rest),
        Some("registry") => registry(&rest),
        Some("verify-registry") => verify_registry(&rest),
        Some("new") => scaffold::create_plugin(&root(), &rest),
        _ => Err(
            "用法：cargo xtask <build|lint-gate|check|pack|affected|registry|verify-registry|new>"
                .into(),
        ),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("xtask: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verify_registry_checks_all_same_version_manifest_metadata() {
        let toml = r#"
schema_version = 1
id = "demo-plugin"
name = "Demo"
version = "0.0.1"
abi_version = "1.0"
decl_version = "1.0"
min_host_version = "0.0.1"
kind = "wasm"
activation = "lazy"
repository = "https://github.com/ZenAppDev/zenpie-plugins"
license = "MIT"
description = "Demo description"

[[modules]]
slot = "provider"
name = "default"
cardinality = "multi"
"#;
        let manifest = Manifest::parse(toml).expect("parse");
        let dir = PluginDir {
            rel: "providers/demo".into(),
            dir: PathBuf::from("providers/demo"),
            manifest,
            crate_name: Some("demo-plugin".into()),
        };
        let sha = "a".repeat(64);
        let entry = registry_entry(&dir, &sha, None, "2026-12-10T00:00:00Z");
        let mut dirs = BTreeMap::new();
        dirs.insert("demo-plugin".to_string(), dir);

        let valid = json!({
            "schema_version": 1,
            "repository": REPOSITORY,
            "revision": 1,
            "updated_at": "2026-12-10T00:00:00Z",
            "plugins": [entry.clone()],
        });
        assert_eq!(verify_registry_value(&valid, &dirs, None).expect("ok"), 1);

        let mut bad_host = entry.clone();
        bad_host["min_host_version"] = json!("0.3.0");
        let bad = json!({
            "schema_version": 1,
            "repository": REPOSITORY,
            "revision": 1,
            "updated_at": "2026-12-10T00:00:00Z",
            "plugins": [bad_host],
        });
        assert!(verify_registry_value(&bad, &dirs, None).is_err());

        let mut bad_license = entry;
        bad_license["license"] = json!("Apache-2.0");
        let bad2 = json!({
            "schema_version": 1,
            "repository": REPOSITORY,
            "revision": 1,
            "updated_at": "2026-12-10T00:00:00Z",
            "plugins": [bad_license],
        });
        assert!(verify_registry_value(&bad2, &dirs, None).is_err());
    }

    fn make_test_plugin_dir(id: &str, rel: &str, replaces: &[&str]) -> PluginDir {
        let replaces_line = if replaces.is_empty() {
            String::new()
        } else {
            let quoted: Vec<String> = replaces.iter().map(|s| format!("\"{s}\"")).collect();
            format!("replaces = [{}]\n", quoted.join(", "))
        };
        let toml = format!(
            r#"
schema_version = 1
id = "{id}"
name = "Test {id}"
version = "0.0.1"
abi_version = "1.0"
decl_version = "1.0"
min_host_version = "0.0.1"
kind = "wasm"
activation = "lazy"
repository = "https://github.com/ZenAppDev/zenpie-plugins"
license = "MIT"
description = "Test description for {id}"
{replaces_line}
[[modules]]
slot = "provider"
name = "default"
cardinality = "multi"
"#
        );
        let manifest = Manifest::parse(&toml).expect("parse manifest");
        PluginDir {
            rel: rel.to_string(),
            dir: PathBuf::from(rel),
            manifest,
            crate_name: Some(id.to_string()),
        }
    }

    #[test]
    fn verify_registry_allows_replaced_missing_dir_only_without_dist() {
        let sha = "a".repeat(64);
        let legacy_std = make_test_plugin_dir("provider-std", "providers/std", &[]);
        let std_entry = registry_entry(&legacy_std, &sha, None, "2026-12-10T00:00:00Z");

        let custom_replacing =
            make_test_plugin_dir("provider-custom", "providers/custom", &["provider-std"]);
        let mut dirs_with_replaces = BTreeMap::new();
        dirs_with_replaces.insert("provider-custom".to_string(), custom_replacing);

        let index = json!({
            "schema_version": 1,
            "repository": REPOSITORY,
            "revision": 1,
            "updated_at": "2026-12-10T00:00:00Z",
            "plugins": [std_entry.clone()],
        });

        // (a) 未传 --dist 且仓库内有插件声明 replaces = ["provider-std"] 时放行
        assert_eq!(
            verify_registry_value(&index, &dirs_with_replaces, None).expect("replaced ok"),
            1
        );

        // (b) 没有任何插件声明 replaces 时严格报错
        let custom_plain = make_test_plugin_dir("provider-custom", "providers/custom", &[]);
        let mut dirs_without_replaces = BTreeMap::new();
        dirs_without_replaces.insert("provider-custom".to_string(), custom_plain);
        let err_unreplaced =
            verify_registry_value(&index, &dirs_without_replaces, None).expect_err("unreplaced");
        assert!(
            err_unreplaced.contains("provider-std: 仓库内没有对应插件目录"),
            "unexpected error: {err_unreplaced}"
        );

        // 即使存在其他被替代的条目，未被 replaces 声明的缺失目录仍须报错
        let legacy_other = make_test_plugin_dir("provider-other", "providers/other", &[]);
        let other_entry = registry_entry(&legacy_other, &sha, None, "2026-12-10T00:00:00Z");
        let index_mixed = json!({
            "schema_version": 1,
            "repository": REPOSITORY,
            "revision": 1,
            "updated_at": "2026-12-10T00:00:00Z",
            "plugins": [std_entry, other_entry],
        });
        let err_mixed =
            verify_registry_value(&index_mixed, &dirs_with_replaces, None).expect_err("mixed");
        assert!(
            err_mixed.contains("provider-other: 仓库内没有对应插件目录"),
            "unexpected error: {err_mixed}"
        );
        assert!(
            !err_mixed.contains("provider-std"),
            "provider-std should be allowed: {err_mixed}"
        );

        // (c) 传了 --dist（发版校验）时，即便被 replaces 声明也必须严格报错
        let err_with_dist =
            verify_registry_value(&index, &dirs_with_replaces, Some(Path::new("dist")))
                .expect_err("dist strict");
        assert!(
            err_with_dist.contains("provider-std: 仓库内没有对应插件目录"),
            "unexpected error: {err_with_dist}"
        );
    }
}
