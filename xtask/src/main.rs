mod changed;
mod lint_gate;
mod registry;
mod scaffold;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use serde_json::{Value, json};
use zenpie_decl::{
    PluginUiDescribe, validate_actions, validate_config_schema, validate_status_view,
};
use zenpie_host::bus::CallContext;
use zenpie_host::wasm::{HostServices, WasmRuntime};
use zenpie_host::{HostPolicy, Manifest, PluginKind};
use zenpie_runtime_profile_agent::DeclarativeAgentSpec;
use zenpie_runtime_simple_provider::DeclarativeProviderSpec;

pub const REPOSITORY: &str = "https://github.com/ZenAppDev/zenpie-plugins";
const CATEGORIES: [&str; 6] = [
    "core",
    "providers",
    "agents",
    "middleware",
    "observers",
    "tools",
];

fn primary_slot(manifest: &Manifest) -> Option<&'static str> {
    manifest.modules.first().map(|m| m.slot.as_str())
}

fn wasm_size_budget_bytes(p: &PluginDir) -> u64 {
    match p.runtime.as_deref() {
        Some("profile-agent") => return 380_000,
        Some("simple-provider") => return 330_000,
        _ => {}
    }
    match p.manifest.id.as_str() {
        "middleware-redact" => 1_280_000,
        "protocol-bridge" => 1_450_000,
        "mcp-hub" => 600_000,
        "observer-usage" => 410_000,
        "provider-zenmux" => 450_000,
        _ => match primary_slot(&p.manifest) {
            Some("agent") => 230_000,
            Some("observer") => 320_000,
            Some("router" | "skills") => 380_000,
            _ => 440_000,
        },
    }
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
}

pub struct PluginDir {
    pub rel: String,
    pub dir: PathBuf,
    pub manifest: Manifest,
    pub crate_name: Option<String>,
    pub runtime: Option<String>,
}

impl PluginDir {
    pub fn build_crate(&self) -> Option<&str> {
        if let Some(name) = self.crate_name.as_deref() {
            return Some(name);
        }
        match self.runtime.as_deref() {
            Some("simple-provider") => Some("zenpie-runtime-simple-provider"),
            Some("profile-agent") => Some("zenpie-runtime-profile-agent"),
            _ => None,
        }
    }
}

fn read_declared_runtime(
    rel: &str,
    dir: &Path,
    has_cargo: bool,
    manifest: &Manifest,
) -> Result<Option<String>, String> {
    let spec_path = dir.join("assets/spec.json");
    if !spec_path.is_file() {
        return Ok(None);
    }
    if has_cargo {
        return Err(format!(
            "{rel}: 不能同时存在 Cargo.toml 和声明式 assets/spec.json"
        ));
    }
    let raw =
        std::fs::read(&spec_path).map_err(|e| format!("{rel}: 读取 assets/spec.json 失败：{e}"))?;
    let val: Value = serde_json::from_slice(&raw)
        .map_err(|e| format!("{rel}: assets/spec.json 不是合法 JSON：{e}"))?;
    let runtime = val
        .get("runtime")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| format!("{rel}: assets/spec.json 缺少非空字符串字段 runtime"))?;
    let primary_slot = primary_slot(manifest);
    match (runtime, primary_slot) {
        ("simple-provider", Some("provider")) | ("profile-agent", Some("agent")) => {
            Ok(Some(runtime.to_string()))
        }
        ("simple-provider", _) => Err(format!(
            "{rel}: runtime simple-provider 仅适用于 provider 槽位"
        )),
        ("profile-agent", _) => Err(format!("{rel}: runtime profile-agent 仅适用于 agent 槽位")),
        (other, _) => Err(format!("{rel}: 未知声明式 runtime `{other}`")),
    }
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
            let rel = format!(
                "{cat}/{}",
                dir.file_name().and_then(|n| n.to_str()).unwrap_or_default()
            );
            let text =
                std::fs::read_to_string(dir.join("plugin.toml")).map_err(|e| e.to_string())?;
            let manifest = Manifest::parse(&text).map_err(|e| format!("{}: {e}", dir.display()))?;
            let has_cargo = dir.join("Cargo.toml").is_file();
            let crate_name = std::fs::read_to_string(dir.join("Cargo.toml"))
                .ok()
                .and_then(|t| {
                    t.lines().find_map(|l| {
                        l.strip_prefix("name = ")
                            .map(|n| n.trim_matches('"').to_string())
                    })
                });
            let runtime = read_declared_runtime(&rel, &dir, has_cargo, &manifest)?;
            out.push(PluginDir {
                rel,
                dir,
                manifest,
                crate_name,
                runtime,
            });
        }
    }
    Ok(out)
}

pub fn arg_value(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1).cloned())
}

fn remap_flags() -> String {
    let mut flags = vec!["-C".to_string(), "link-arg=-zstack-size=262144".to_string()];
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
    flags.join("\x1f")
}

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
            p.build_crate().is_some()
                && only.as_ref().is_none_or(|set| set.contains(&p.manifest.id))
        })
        .collect();
    if selected.is_empty() {
        println!("skip  build                  本次无需要编译的 Core Wasm 插件");
        return Ok(());
    }

    let mut crates: BTreeSet<&str> = BTreeSet::new();
    for p in &selected {
        if let Some(c) = p.build_crate() {
            crates.insert(c);
        }
    }

    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let mut cmd = Command::new(&cargo);
    cmd.current_dir(root())
        .args(["build", "--release", "--target", "wasm32-unknown-unknown"])
        .env("CARGO_ENCODED_RUSTFLAGS", remap_flags())
        .env_remove("RUSTFLAGS");
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--config" && i + 1 < args.len() {
            cmd.args(["--config", &args[i + 1]]);
            i += 1;
        }
        i += 1;
    }
    for c in &crates {
        cmd.args(["-p", c]);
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
        let Some(c) = p.build_crate() else { continue };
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

fn check_declarative_spec(p: &PluginDir, manifest_text: &str) -> Result<(), String> {
    let Some(runtime) = p.runtime.as_deref() else {
        return Ok(());
    };
    let min_required = zenpie_host::Version::new(0, 2, 4);
    let min_host = p
        .manifest
        .min_host_version
        .as_deref()
        .ok_or_else(|| "声明式插件必须声明 min_host_version >= \"0.2.4\"".to_string())?
        .parse::<zenpie_host::Version>()
        .map_err(|_| "min_host_version 不是合法 SemVer".to_string())?;
    if min_host < min_required {
        return Err(format!(
            "声明式插件要求 min_host_version >= 0.2.4（当前 {min_host}）"
        ));
    }
    let bytes = std::fs::read(p.dir.join("assets/spec.json"))
        .map_err(|e| format!("读取 assets/spec.json 失败：{e}"))?;
    match runtime {
        "simple-provider" => {
            let spec = DeclarativeProviderSpec::parse_json(&bytes)?;
            if spec.plugin_id != p.manifest.id {
                return Err(format!(
                    "spec.plugin_id {} 与清单 id {} 不一致",
                    spec.plugin_id, p.manifest.id
                ));
            }
            let ui: PluginUiDescribe = serde_json::from_value(spec.describe(None))
                .map_err(|e| format!("describe JSON 非法：{e}"))?;
            if let Some(schema) = ui.config_schema.as_ref() {
                validate_config_schema(schema).map_err(|e| format!("config_schema 非法：{e}"))?;
            }
            validate_actions(&ui.actions).map_err(|e| format!("actions 非法：{e}"))?;
            if let Some(status) = ui.status.as_ref() {
                validate_status_view(status).map_err(|e| format!("status 非法：{e}"))?;
            }
            Ok(())
        }
        "profile-agent" => {
            let spec = DeclarativeAgentSpec::parse_json(&bytes)?;
            spec.self_check(manifest_text)
        }
        other => Err(format!("未知 declarative runtime `{other}`")),
    }
}

fn smoke_declarative_wasm(
    rt: &WasmRuntime,
    tok: &tokio::runtime::Runtime,
    module: zenpie_host::wasm::WasmModule,
    p: &PluginDir,
) -> Result<(), String> {
    let Some(runtime) = p.runtime.as_deref() else {
        return Ok(());
    };
    let services = HostServices {
        assets_dir: Some(p.dir.join("assets")),
        ..HostServices::default()
    };
    let plugin = rt.plugin(module, &p.manifest, services);
    let (iface, func) = match runtime {
        "simple-provider" => ("provider", "list-providers"),
        "profile-agent" => ("agent", "list-agents"),
        other => return Err(format!("未知 declarative runtime `{other}`")),
    };
    let payload = serde_json::to_vec(&json!({})).map_err(|e| e.to_string())?;
    let primary = tok
        .block_on(plugin.call(&CallContext::host(), iface, func, payload.clone()))
        .map_err(|e| format!("{iface}#{func} 陷阱：{e}"))?
        .into_result()
        .map_err(|e| format!("{iface}#{func} 返回错误：{e}"))?;
    if !primary.as_array().is_some_and(|a| !a.is_empty()) {
        return Err(format!("{iface}#{func} 返回空列表"));
    }
    let desc = tok
        .block_on(plugin.call(&CallContext::host(), "ui-decl", "describe", payload))
        .map_err(|e| format!("ui-decl#describe 陷阱：{e}"))?
        .into_result()
        .map_err(|e| format!("ui-decl#describe 返回错误：{e}"))?;
    if !desc.is_object() {
        return Err("ui-decl#describe 必须返回对象".into());
    }
    Ok(())
}

fn check(args: &[String]) -> Result<(), String> {
    run_lint_gate()?;

    let list = plugins()?;
    let only = parse_only_filter(args, &list)?;
    let mut ids = BTreeMap::new();
    let rt = WasmRuntime::default();
    let tok = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .map_err(|e| e.to_string())?;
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
        let expected_cat = match primary_slot(&p.manifest) {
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
        if p.runtime.is_some() {
            match std::fs::read_to_string(p.dir.join("plugin.toml")) {
                Ok(text) => {
                    if let Err(e) = check_declarative_spec(p, &text) {
                        errors.push(format!("{}: {e}", p.rel));
                    }
                }
                Err(e) => errors.push(format!("{}: {e}", p.rel)),
            }
        }
        if p.manifest.kind == PluginKind::Wasm && p.build_crate().is_none() {
            println!("skip  {:<22} 尚无实现代码，只校验清单", p.manifest.id);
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
                    let budget = wasm_size_budget_bytes(p);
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
                            let size = bytes.len();
                            if p.runtime.is_some()
                                && let Err(e) = smoke_declarative_wasm(&rt, &tok, m, p)
                            {
                                errors.push(format!("{}: declarative smoke {e}", p.rel));
                                continue;
                            }
                            println!(
                                "ok    {:<22} Stage 4 通过（{} / {} 字节，编译 {:?}）",
                                p.manifest.id,
                                size,
                                budget,
                                started.elapsed()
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
            && (p.build_crate().is_none() || !p.dir.join("plugin.wasm").is_file())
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

pub fn now_rfc3339() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs()) as i64;
    zenpie_plugins_kit::format_unix_secs_rfc3339(secs)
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
        Some("registry") => plugins().and_then(|list| registry::build_registry(&root(), &list, &rest)),
        Some("verify-registry") => {
            plugins().and_then(|list| registry::verify_registry(&root(), &list, &rest))
        }
        Some("unpublished") => {
            plugins().and_then(|list| registry::unpublished(&root(), &list, &rest))
        }
        Some("new") => scaffold::create_plugin(&root(), &rest),
        _ => Err(
            "用法：cargo xtask <build|lint-gate|check|pack|affected|registry|verify-registry|unpublished|new>"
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
