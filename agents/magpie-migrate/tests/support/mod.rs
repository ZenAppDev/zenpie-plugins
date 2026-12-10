//! `tests/wasm.rs` 的夹具：真实 `plugin.wasm` + 以临时目录为 `$HOME` 的真实本地探测。

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, LazyLock};

use serde_json::{Value, json};
use zenpie_host::HostPolicy;
use zenpie_host::Manifest;
use zenpie_host::bus::{CallContext, PluginError};
use zenpie_host::wasm::{FsLocalProbe, HostServices, LogSink, MemorySink, WasmPlugin, WasmRuntime};

/// 本 crate 编译出的 Core Wasm（`wasm32-unknown-unknown`）：首次用到时由 cargo 构建，之后按指纹增量。
static PLUGIN_WASM: LazyLock<Vec<u8>> = LazyLock::new(|| {
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let workspace = crate_dir.join("../..");
    let target_root = std::env::var_os("CARGO_TARGET_DIR")
        .map_or_else(|| workspace.join("target"), PathBuf::from);
    // 单独的 target 目录：不与 `cargo xtask build` 的 RUSTFLAGS 互相挤掉对方的缓存
    let target_dir = target_root.join("agent-magpie-migrate-wasm");
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut cmd = Command::new(cargo);
    cmd.args([
        "build",
        "--release",
        "--target",
        "wasm32-unknown-unknown",
        "--manifest-path",
    ])
    .arg(crate_dir.join("Cargo.toml"))
    .arg("--target-dir")
    .arg(&target_dir)
    // 与 `cargo xtask build` 相同的 256 KiB 栈；外层的 `-D warnings` 等标志不传给这次构建
    .env("RUSTFLAGS", "-C link-arg=-zstack-size=262144")
    .env_remove("CARGO_ENCODED_RUSTFLAGS")
    .env_remove("CARGO_BUILD_TARGET");
    if let Some(config) = std::env::var_os("ZENPIE_SDK_CONFIG") {
        cmd.arg("--config").arg(config);
    }
    let out = cmd.output().expect("无法启动 cargo 编译 plugin.wasm");
    assert!(
        out.status.success(),
        "plugin.wasm 编译失败（需要 `rustup target add wasm32-unknown-unknown`）：\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let wasm = target_dir.join("wasm32-unknown-unknown/release/agent_magpie_migrate.wasm");
    std::fs::read(&wasm).unwrap_or_else(|e| panic!("读取 {} 失败：{e}", wasm.display()))
});

/// 本插件的 `plugin.toml`。
pub fn manifest() -> Manifest {
    let text = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("plugin.toml"))
        .expect("读取 plugin.toml");
    Manifest::parse(&text).expect("解析 plugin.toml")
}

/// 一个已加载的插件实例；宿主的本地探测以 `home` 为 `$HOME`。
pub struct Fixture {
    /// 被测插件。
    pub plugin: Arc<WasmPlugin>,
    /// 作为 `$HOME` 的临时目录，测试结束自动删除。
    pub home: PathBuf,
    /// 插件写到宿主的日志。
    pub logs: Arc<MemorySink>,
    /// 持有临时目录，测试结束自动删除。
    _dir: tempfile::TempDir,
}

impl Fixture {
    /// 加载插件：`$CONFIG_DIR` 是临时目录下的 `.config`（没设 `$XDG_CONFIG_HOME` 时的默认值），
    /// `PATH` 里没有任何程序。
    pub fn new() -> Self {
        Self::load(".config", |_| None)
    }

    /// 加载插件，并把 `$CONFIG_DIR` 指到临时目录下的 `config_rel`。
    pub fn with_config_dir_rel(config_rel: &str) -> Self {
        Self::load(config_rel, |_| None)
    }

    /// 加载插件：`$CONFIG_DIR` 是临时目录下的 `config_rel`；`path_env` 拿到 `$HOME`，返回插件的 `PATH`。
    pub fn load(config_rel: &str, path_env: impl FnOnce(&Path) -> Option<OsString>) -> Self {
        let dir = tempfile::tempdir().expect("临时目录");
        let home = dir.path().to_path_buf();
        let manifest = manifest();
        manifest
            .validate(&HostPolicy::default())
            .expect("plugin.toml 通过 Stage 0 校验");
        let runtime = WasmRuntime::default();
        let module = runtime
            .compile(LazyLock::force(&PLUGIN_WASM), &manifest)
            .expect("plugin.wasm 通过 Stage 4 校验");
        let logs = Arc::new(MemorySink::default());
        let services = HostServices {
            local_probe: Some(Arc::new(
                FsLocalProbe::new(&home)
                    .with_config_dir(home.join(config_rel))
                    .with_path_env(path_env(&home)),
            )),
            logs: Some(logs.clone() as Arc<dyn LogSink>),
            ..HostServices::default()
        };
        let plugin = runtime.plugin(module, &manifest, services);
        Self {
            plugin,
            home,
            logs,
            _dir: dir,
        }
    }

    /// 在沙箱里写一个文本文件（自动建父目录），Unix 下权限 `0600`，与 `gateway.json` 一样。
    pub fn write(&self, rel: &str, text: &str) {
        let path = self.home.join(rel);
        std::fs::create_dir_all(path.parent().expect("父目录")).expect("建目录");
        std::fs::write(&path, text).expect("写文件");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
        }
    }

    /// 在 `home` 下放一个可执行文件（Unix 下 `0700`），返回它在 `PATH` 里所在的目录。
    #[cfg(unix)]
    pub fn put_program(home: &Path, rel: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = home.join(rel);
        std::fs::create_dir_all(path.parent().expect("父目录")).expect("建目录");
        std::fs::write(&path, "#!/bin/sh\nexit 0\n").expect("写程序");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).expect("chmod");
        path.parent().expect("父目录").to_path_buf()
    }

    /// 读沙箱里的文本文件。
    pub fn read(&self, rel: &str) -> Option<String> {
        std::fs::read_to_string(self.home.join(rel)).ok()
    }

    /// 把沙箱里的 JSON 文件读成 `Value`。
    pub fn json(&self, rel: &str) -> Value {
        serde_json::from_str(&self.read(rel).unwrap_or_else(|| panic!("读取 {rel} 失败")))
            .expect("JSON")
    }

    /// 以 `~/` 开头的虚拟路径在沙箱里的真实路径（对 `$HOME` 做规范化，同宿主解析白名单的方式）。
    pub fn real(&self, virtual_path: &str) -> PathBuf {
        std::fs::canonicalize(&self.home)
            .unwrap_or_else(|_| self.home.clone())
            .join(virtual_path.strip_prefix("~/").expect("~/ 开头"))
    }

    /// 宿主落盘前的白名单复核（`SyncExecutor::preview` 的第一步）：路径按本插件清单的
    /// `agent_paths` 解析成可写的真实路径，解析不了就拒绝。
    pub fn writable(&self, path: &str) -> PathBuf {
        FsLocalProbe::new(&self.home)
            .resolve_for_write(&manifest().capabilities, path)
            .unwrap_or_else(|e| panic!("{path} 应在 agent_paths 内：{}", e.message))
    }

    /// 调用一个导出函数并拆开 `result` 信封。
    pub async fn call(
        &self,
        interface: &str,
        function: &str,
        args: Value,
    ) -> Result<Value, PluginError> {
        let out = self
            .plugin
            .call(
                &CallContext::host(),
                interface,
                function,
                serde_json::to_vec(&args).expect("json"),
            )
            .await
            .expect("导出调用不应陷阱");
        out.into_result()
    }

    /// `agent` 接口里带 `input` 的导出函数；`agent-id` 取 `list-agents` 给的第一个，同桌面端。
    pub async fn agent(&self, function: &str, input: Value) -> Result<Value, PluginError> {
        self.call(
            "agent",
            function,
            json!({"agent-id": "magpie-migrate", "input": input}),
        )
        .await
    }

    /// 插件写到宿主的日志行。
    pub fn log_lines(&self) -> Vec<String> {
        self.logs.logs().into_iter().map(|l| l.message).collect()
    }
}

/// 桌面端「预览 Diff」时交给 `plan-sync` 的输入：网关地址、给这个条目签发的 Key、模型与规则。
/// 本插件用不到这些，但必须能在它们存在时照常工作。
pub fn desktop_input() -> Value {
    json!({
        "scope": "global",
        "sync_models": true,
        "sync_mcp": true,
        "gateway": {
            "base_url": "http://127.0.0.1:3625",
            "api_key": "zpk_test",
            "models": ["provider-std/openai/gpt-test"],
            "model_details": []
        },
        "rules": "Use ZenPie MCP.",
        "skills": []
    })
}
