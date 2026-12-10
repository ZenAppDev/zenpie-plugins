//! 插件仓工具链（05-plugin-discovery-update.md §2.2）：
//!
//! ```text
//! cargo xtask build                 # 全部插件编译为 Core Wasm，复制到各插件目录的 plugin.wasm
//! cargo xtask check                 # Stage 0 清单校验 + Stage 4 wasmi 静态校验（复用 zenpie-host）
//! cargo xtask pack [--out dist]     # 确定性 .zenpie-plugin + .sha256
//! cargo xtask registry [--dist dist] [--only <id>...]   # 重建 registry.json（只有变化才递增 revision）
//! cargo xtask verify-registry [--dist dist]             # 断言 registry.json 与 dist 一致
//! ```
//!
//! 规则全部复用主仓 `zenpie-host`（Manifest 校验、Core Wasm ABI 校验、打包），插件仓不另写一套。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use serde_json::{Value, json};
use zenpie_host::wasm::WasmRuntime;
use zenpie_host::{HostPolicy, Manifest, PluginKind};

const REPOSITORY: &str = "https://github.com/ZenAppDev/zenpie-plugins";
const CATEGORIES: [&str; 5] = ["core", "providers", "agents", "middleware", "observers"];

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
}

/// 一个插件目录。
struct PluginDir {
    rel: String,
    dir: PathBuf,
    manifest: Manifest,
    /// 可选的改名替换声明（来自 `plugin.toml` 顶层 `replaces = [...]`），空时不写入 `registry.json`。
    replaces: Vec<String>,
    crate_name: Option<String>,
}

/// 解析 `plugin.toml` 顶层可选 `replaces = ["old-id", ...]` 声明（兼容未升级旧版 `zenpie-host`）。
fn parse_replaces(toml_text: &str) -> Result<Vec<String>, String> {
    let mut in_array = false;
    let mut buf = String::new();
    for raw_line in toml_text.lines() {
        let line = strip_toml_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if !in_array {
            if line.starts_with('[') {
                // 已离开顶层表
                break;
            }
            if let Some(rest) = line.strip_prefix("replaces") {
                let rest = rest.trim_start();
                if let Some(after_eq) = rest.strip_prefix('=') {
                    let val = after_eq.trim();
                    if !val.starts_with('[') {
                        return Err("replaces 必须是字符串数组".into());
                    }
                    buf.push_str(val);
                    if val.contains(']') {
                        break;
                    }
                    in_array = true;
                }
            }
        } else {
            buf.push(' ');
            buf.push_str(line);
            if line.contains(']') {
                break;
            }
        }
    }
    if buf.is_empty() {
        return Ok(Vec::new());
    }
    let trimmed = buf.trim();
    let inner = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .ok_or_else(|| "replaces 数组语法不完整".to_string())?;
    let mut out = Vec::new();
    for item in inner.split(',') {
        let item = item.trim();
        if item.is_empty() {
            continue;
        }
        let s = item
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .or_else(|| item.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
            .ok_or_else(|| format!("replaces 条目 `{item}` 必须是字符串"))?;
        if !s.is_empty() && !out.iter().any(|x| x == s) {
            out.push(s.to_string());
        }
    }
    Ok(out)
}

fn strip_toml_comment(line: &str) -> &str {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if in_double {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
        } else if in_single {
            if ch == '\'' {
                in_single = false;
            }
        } else {
            match ch {
                '"' => in_double = true,
                '\'' => in_single = true,
                '#' => return &line[..idx],
                _ => {}
            }
        }
    }
    line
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
            let replaces = parse_replaces(&text).map_err(|e| format!("{}: {e}", dir.display()))?;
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
                replaces,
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

fn build(args: &[String]) -> Result<(), String> {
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
    let list = plugins()?;
    for p in &list {
        if let Some(c) = &p.crate_name {
            cmd.args(["-p", c]);
        }
    }
    let status = cmd.status().map_err(|e| e.to_string())?;
    if !status.success() {
        return Err("插件编译失败".into());
    }
    for p in &list {
        let Some(c) = &p.crate_name else { continue };
        let wasm = root()
            .join("target/wasm32-unknown-unknown/release")
            .join(format!("{}.wasm", c.replace('-', "_")));
        std::fs::copy(&wasm, p.dir.join("plugin.wasm"))
            .map_err(|e| format!("复制 {}：{e}", wasm.display()))?;
        println!(
            "built {:<20} {} bytes",
            p.manifest.id,
            std::fs::metadata(p.dir.join("plugin.wasm")).map_or(0, |m| m.len())
        );
    }
    Ok(())
}

fn check() -> Result<(), String> {
    let list = plugins()?;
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
        let expected_cat = match p.manifest.primary_slot().map(|s| s.as_str()) {
            Some("router" | "mcp" | "skills" | "protocol") => "core",
            Some("provider") => "providers",
            Some("agent") => "agents",
            Some("middleware") => "middleware",
            _ => "observers",
        };
        if !p.rel.starts_with(expected_cat) {
            errors.push(format!("{}: 槽位应放在 {expected_cat}/ 下", p.rel));
        }
        if let Err(e) = check_icon(&p.dir) {
            errors.push(format!("{}: {e}", p.rel));
        }
        if p.manifest.kind == PluginKind::Wasm && p.crate_name.is_none() {
            println!(
                "skip  {:<20} 尚无实现代码（无 Cargo.toml），只校验清单",
                p.manifest.id
            );
            continue;
        }
        if p.manifest.kind == PluginKind::Wasm {
            match std::fs::read(p.dir.join("plugin.wasm")) {
                Ok(bytes) => match rt.compile(&bytes, &p.manifest) {
                    Ok(m) => println!(
                        "ok    {:<20} Stage 4 通过（{} 字节，编译 {:?}）",
                        p.manifest.id,
                        m.size(),
                        m.compile_time()
                    ),
                    Err(e) => errors.push(format!("{}: Stage 4 [{}] {e}", p.rel, e.code())),
                },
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

/// 图标守门（03-plugin-abi.md §6.1）：`<= 32 KB`、SVG 根元素、无脚本 / 事件属性 / 外链。
fn check_icon(dir: &Path) -> Result<(), String> {
    let path = dir.join("icon.svg");
    let Ok(raw) = std::fs::read(&path) else {
        return Ok(());
    };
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
    let out = root().join(arg_value(args, "--out").unwrap_or_else(|| "dist".into()));
    std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;
    for p in plugins()? {
        if p.manifest.kind == PluginKind::Wasm
            && (p.crate_name.is_none() || !p.dir.join("plugin.wasm").is_file())
        {
            println!("skip  {:<20} 尚无 plugin.wasm", p.manifest.id);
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
        println!("pack  {:<20} {sha}  {name}", p.manifest.id);
    }
    Ok(())
}

/// RFC 3339 UTC 当前时间（不引入时间库）。
fn now_rfc3339() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs()) as i64;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Howard Hinnant 的 civil_from_days
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem / 60 % 60,
        rem % 60
    )
}

fn read_sha(dist: &Path, name: &str) -> Option<String> {
    let text = std::fs::read_to_string(dist.join(format!("{name}.sha256"))).ok()?;
    text.split_whitespace().next().map(str::to_string)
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
        "slots": m.modules.iter().map(|md| json!({"slot": md.slot.as_str(), "cardinality": format!("{:?}", md.cardinality).to_lowercase()})).collect::<Vec<_>>(),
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
    if !p.replaces.is_empty() {
        entry["replaces"] = json!(p.replaces);
    }
    entry
}

fn registry(args: &[String]) -> Result<(), String> {
    let dist = root().join(arg_value(args, "--dist").unwrap_or_else(|| "dist".into()));
    let path = root().join("registry.json");
    let old: Value = std::fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(Value::Null);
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
    let changed = old["plugins"] != json!(entries) || old["schema_version"] != json!(1);
    let revision = old["revision"].as_u64().unwrap_or(0) + u64::from(changed);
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

/// 校验 `registry.json`：Schema 完整、每个条目与仓库内 `plugin.toml` 的 id / version / path / kind / 槽位一致，
/// `download_url` 严格属于本仓 Release 且与 tag 对应；给了 `--dist` 时再核对归档 SHA-256。
fn verify_registry(args: &[String]) -> Result<(), String> {
    let index: Value = serde_json::from_slice(
        &std::fs::read(root().join("registry.json")).map_err(|e| e.to_string())?,
    )
    .map_err(|e| format!("registry.json 不是合法 JSON：{e}"))?;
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
    let dirs: BTreeMap<String, PluginDir> = plugins()?
        .into_iter()
        .map(|p| (p.manifest.id.clone(), p))
        .collect();
    let dist = arg_value(args, "--dist").map(|d| root().join(d));
    let mut seen = std::collections::BTreeSet::new();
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
        let Some(p) = dirs.get(&id) else {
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
        // 版本可以落后于仓库（尚未发版），但不能超前；同版本时 tag / 下载地址 / abi_version 必须与清单一致。
        // 落后时 abi_version 描述的是已发布的旧产物（如升级 SDK 后、发版前），不与当前清单比较。
        if e["version"] == json!(m.version) {
            if e["tag"] != json!(tag) || e["download_url"] != json!(expect_url) {
                errors.push(format!("{id}: tag / download_url 必须是 {expect_url}"));
            }
            if e["abi_version"] != json!(m.abi_version) {
                errors.push(format!("{id}: abi_version 与 plugin.toml 不一致"));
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
            if entry_replaces != p.replaces {
                errors.push(format!("{id}: replaces 与 plugin.toml 不一致"));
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
        if let Some(d) = &dist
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
        println!("registry.json 校验通过（{} 个条目）", seen.len());
        Ok(())
    } else {
        Err(errors.join("\n"))
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let rest = args.get(1..).map(<[String]>::to_vec).unwrap_or_default();
    let result = match args.first().map(String::as_str) {
        Some("build") => build(&rest),
        Some("check") => check(),
        Some("pack") => pack(&rest),
        Some("registry") => registry(&rest),
        Some("verify-registry") => verify_registry(&rest),
        _ => Err(
            "用法：cargo xtask <build|check|pack|registry|verify-registry [--dist dist]>".into(),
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
    fn parse_replaces_handles_single_multiline_and_absent() {
        let none = "schema_version = 1\nid = \"a\"\n[capabilities]\nreplaces = [\"ignored\"]\n";
        assert!(parse_replaces(none).expect("none").is_empty());

        let single = "schema_version = 1\nid = \"protocol-bridge\"\nreplaces = [\"protocol-hub\"] # renamed\n";
        assert_eq!(
            parse_replaces(single).expect("single"),
            vec!["protocol-hub".to_string()]
        );

        let multi =
            "schema_version = 1\nreplaces = [\n  \"old-a\",\n  \"old-b\", # comment\n]\n[ui]\n";
        assert_eq!(
            parse_replaces(multi).expect("multi"),
            vec!["old-a".to_string(), "old-b".to_string()]
        );
    }
}
