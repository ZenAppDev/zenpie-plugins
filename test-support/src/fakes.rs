//! 测试夹具专用的本地可控时钟、内存日志/事件汇与文件系统探测包装器。
//!
//! 独立实现于 `test-support` 内，避免耦合主仓 `zenpie-core` / `zenpie-host` 的内部测试辅助 API。

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use serde_json::Value;
use zenpie_core::Clock;
use zenpie_host::Capabilities;
use zenpie_host::bus::PluginError;
use zenpie_host::wasm::{EventSink, LocalProbe, LogRecord, LogSink};

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// 可控单调时钟：供 KeyPool 冷却与退避端到端测试推进时间。
#[derive(Debug)]
pub struct ManualClock {
    now: Mutex<Instant>,
}

impl ManualClock {
    /// 以当前系统单调时刻初始化可控时钟。
    pub fn new() -> Self {
        Self {
            now: Mutex::new(Instant::now()),
        }
    }

    /// 向前推进可控时钟。
    pub fn advance(&self, delta: Duration) {
        let mut guard = lock(&self.now);
        *guard += delta;
    }
}

impl Default for ManualClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for ManualClock {
    fn now(&self) -> Instant {
        *lock(&self.now)
    }
}

/// 内存日志与事件收集器（同时实现 `LogSink` 与 `EventSink`）。
#[derive(Debug, Default)]
pub struct MemorySink {
    logs: Mutex<Vec<LogRecord>>,
    events: Mutex<Vec<(String, String, Value)>>,
}

impl MemorySink {
    /// 获取已收集的全部插件日志记录。
    pub fn logs(&self) -> Vec<LogRecord> {
        lock(&self.logs).clone()
    }

    /// 获取已收集的全部插件事件（`(plugin_id, module_id, event)`）。
    pub fn events(&self) -> Vec<(String, String, Value)> {
        lock(&self.events).clone()
    }
}

impl LogSink for MemorySink {
    fn log(&self, record: LogRecord) {
        lock(&self.logs).push(record);
    }
}

impl EventSink for MemorySink {
    fn emit(&self, plugin_id: &str, module_id: &str, event: Value) {
        lock(&self.events).push((plugin_id.to_string(), module_id.to_string(), event));
    }
}

/// 面向 Agent 端到端测试的沙箱文件系统探测包装器。
///
/// 复用宿主 `zenpie_host::wasm::FsLocalProbe` 校验 `$HOME/`、`~/`、`$CONFIG_DIR/` 等路径，
/// 并额外支持在测试中注入 `$WORKSPACE/` 沙箱根与关闭宿主机 `PATH` 可执行文件探测。
#[derive(Debug, Clone)]
pub struct FsLocalProbe {
    inner: zenpie_host::wasm::FsLocalProbe,
    workspace: Option<PathBuf>,
    disable_path_probe: bool,
}

impl FsLocalProbe {
    /// 以指定沙箱 `$HOME` 目录初始化本地探测夹具。
    pub fn new(home: impl Into<PathBuf>) -> Self {
        Self {
            inner: zenpie_host::wasm::FsLocalProbe::new(home),
            workspace: None,
            disable_path_probe: false,
        }
    }

    /// 为 `$WORKSPACE/` 虚拟路径设置沙箱项目根目录。
    #[must_use]
    pub fn with_workspace(mut self, workspace: Option<PathBuf>) -> Self {
        self.workspace = workspace;
        self
    }

    /// 控制是否跳过宿主机 `PATH` 二进制探测（传入 `None` 时 `probe_binary` 恒返回 `Ok(None)`）。
    #[must_use]
    pub fn with_path_env(mut self, path_env: Option<OsString>) -> Self {
        self.disable_path_probe = path_env.is_none();
        self
    }

    fn resolve_workspace_path(
        &self,
        caps: &Capabilities,
        virtual_path: &str,
    ) -> Result<Option<PathBuf>, PluginError> {
        let rest = if virtual_path == "$WORKSPACE" {
            ""
        } else if let Some(r) = virtual_path.strip_prefix("$WORKSPACE/") {
            r
        } else {
            return Ok(None);
        };
        let ws = self.workspace.as_ref().ok_or_else(|| {
            PluginError::capability_denied("当前没有打开项目（$WORKSPACE 未设置）")
        })?;
        let rel = Path::new(rest);
        if rel
            .components()
            .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
        {
            return Err(PluginError::invalid_input("虚拟路径不允许 .. 或绝对路径"));
        }
        let target = ws.join(rel);
        let allowed = caps.agent_paths.iter().any(|pattern| {
            let trimmed = pattern.trim_end_matches("/**").trim_end_matches("/*");
            let pat_rest = if trimmed == "$WORKSPACE" {
                Some("")
            } else {
                trimmed.strip_prefix("$WORKSPACE/")
            };
            pat_rest.is_some_and(|r| target.starts_with(ws.join(r)))
        });
        if !allowed {
            return Err(PluginError::capability_denied(format!(
                "路径 `{virtual_path}` 不在 agent_paths 声明范围内"
            )));
        }
        Ok(Some(target))
    }
}

impl LocalProbe for FsLocalProbe {
    fn path_exists(&self, caps: &Capabilities, virtual_path: &str) -> Result<bool, PluginError> {
        if let Some(target) = self.resolve_workspace_path(caps, virtual_path)? {
            return Ok(target.exists());
        }
        self.inner.path_exists(caps, virtual_path)
    }

    fn read_text_file(
        &self,
        caps: &Capabilities,
        virtual_path: &str,
        max_bytes: u32,
    ) -> Result<Option<String>, PluginError> {
        if let Some(target) = self.resolve_workspace_path(caps, virtual_path)? {
            let bytes = match std::fs::read(&target) {
                Ok(b) => b,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(e) => return Err(PluginError::internal(format!("读取文件失败：{e}"))),
            };
            if bytes.len() > max_bytes as usize {
                return Err(PluginError::invalid_input(format!(
                    "文件大小 {} 字节超过限制 {max_bytes}",
                    bytes.len()
                )));
            }
            let text = String::from_utf8(bytes)
                .map_err(|_| PluginError::invalid_input("文件内容不是合法 UTF-8"))?;
            return Ok(Some(text));
        }
        self.inner.read_text_file(caps, virtual_path, max_bytes)
    }

    fn list_dir(
        &self,
        caps: &Capabilities,
        virtual_path: &str,
    ) -> Result<Vec<String>, PluginError> {
        if let Some(target) = self.resolve_workspace_path(caps, virtual_path)? {
            let entries = match std::fs::read_dir(&target) {
                Ok(rd) => rd,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
                Err(e) => return Err(PluginError::internal(format!("读取目录失败：{e}"))),
            };
            let mut names = Vec::new();
            for entry in entries.flatten() {
                if let Some(name) = entry.file_name().to_str() {
                    names.push(name.to_string());
                }
            }
            names.sort();
            return Ok(names);
        }
        self.inner.list_dir(caps, virtual_path)
    }

    fn probe_binary(
        &self,
        caps: &Capabilities,
        binary: &str,
    ) -> Result<Option<Value>, PluginError> {
        if self.disable_path_probe {
            return Ok(None);
        }
        self.inner.probe_binary(caps, binary)
    }
}
