//! 官方插件真实 `wasmi` 端到端测试共享夹具。
//!
//! 统一取代各插件目录下重复维护的 `tests/support/mod.rs`：按需将目标 crate 编译为
//! `wasm32-unknown-unknown`（进程内按 crate 名缓存），经 Stage 0 / Stage 4 校验装入
//! `WasmRuntime`，并提供可控假 HTTP、真实 `HostKeyPools`、内存设置与插件隔离 KV 存储。

use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use serde_json::{Value, json};
use zenpie_core::{Clock, Health, KeyId, KeySlot, ManualClock, PoolConfig, Strategy};
use zenpie_host::bus::{BoxFuture, CallContext, PluginError};
use zenpie_host::wasm::{
    Body, CallOutput, HostGrants, HostKeyPools, HostServices, HttpTransport, InboundResponse,
    LocalProbe, MemorySettings, MemorySink, OutboundRequest, PluginStorage, WasmPlugin,
    WasmRuntime, unwrap_result,
};
pub use zenpie_host::wasm::{FsLocalProbe, LocalProbe as HostLocalProbe};
use zenpie_host::{HostPolicy, Manifest};
use zenpie_plugins_kit::{b64_decode, header};

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// 向上遍历查找包含 `[workspace]` 的工作区根目录（避免硬编码 `../..` 相对深度）。
fn find_workspace_root(crate_dir: &Path) -> PathBuf {
    for dir in crate_dir.ancestors() {
        let cargo_toml = dir.join("Cargo.toml");
        if let Ok(content) = std::fs::read_to_string(&cargo_toml)
            && content.contains("[workspace]")
        {
            return dir.to_path_buf();
        }
    }
    crate_dir.join("../..")
}

/// 按需把目标插件 crate 编译成 `wasm32-unknown-unknown`，进程内按 `crate_name` 缓存一次。
pub fn compile_plugin_wasm(crate_dir: &Path, crate_name: &str) -> Arc<Vec<u8>> {
    static CACHE: OnceLock<Mutex<BTreeMap<String, Arc<Vec<u8>>>>> = OnceLock::new();
    let mut cache = lock(CACHE.get_or_init(|| Mutex::new(BTreeMap::new())));
    if let Some(bytes) = cache.get(crate_name) {
        return Arc::clone(bytes);
    }

    let workspace = find_workspace_root(crate_dir);
    let target_root = std::env::var_os("CARGO_TARGET_DIR")
        .map_or_else(|| workspace.join("target"), PathBuf::from);
    // 共享独立 target 目录：避免与 `cargo xtask build` 的 `--remap-path-prefix` 互相挤掉缓存，同时跨插件复用依赖产物
    let target_dir = target_root.join("test-wasm");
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
    .env("RUSTFLAGS", "-C link-arg=-zstack-size=262144")
    .env_remove("CARGO_ENCODED_RUSTFLAGS")
    .env_remove("CARGO_BUILD_TARGET");
    if let Some(config) = std::env::var_os("ZENPIE_SDK_CONFIG") {
        cmd.arg("--config").arg(config);
    }
    let out = cmd.output().expect("无法启动 cargo 编译 plugin.wasm");
    assert!(
        out.status.success(),
        "{crate_name} plugin.wasm 编译失败（需要 `rustup target add wasm32-unknown-unknown`）：\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let wasm = target_dir.join(format!(
        "wasm32-unknown-unknown/release/{}.wasm",
        crate_name.replace('-', "_")
    ));
    let bytes = Arc::new(
        std::fs::read(&wasm).unwrap_or_else(|e| panic!("读取 {} 失败：{e}", wasm.display())),
    );
    cache.insert(crate_name.to_string(), Arc::clone(&bytes));
    bytes
}

#[derive(Clone, Default)]
struct MemStorageEntry {
    version: u64,
    cas_framed: bool,
    payload: Vec<u8>,
}

type StorageMap = BTreeMap<(String, String), MemStorageEntry>;

/// 插件隔离内存 KV 存储（与 `zenpie-host::DirStorage` 对齐，支持 `mem.*` 易失键乐观 CAS 帧）。
#[derive(Clone)]
pub struct MemoryStorage {
    plugin_id: String,
    data: Arc<Mutex<StorageMap>>,
}

impl MemoryStorage {
    /// 创建绑定到指定插件 ID 的内存存储。
    pub fn new(plugin_id: impl Into<String>) -> Self {
        Self {
            plugin_id: plugin_id.into(),
            data: Arc::new(Mutex::new(BTreeMap::new())),
        }
    }

    /// 读取当前插件下指定键的 JSON 内容。
    pub fn read_json(&self, key: &str) -> Option<Value> {
        let raw = lock(&self.data)
            .get(&(self.plugin_id.clone(), key.to_string()))
            .map(|e| e.payload.clone())?;
        serde_json::from_slice(&raw).ok()
    }

    /// 写入当前插件下指定键的原始字节。
    pub fn write_raw(&self, key: &str, data: &[u8]) {
        lock(&self.data).insert(
            (self.plugin_id.clone(), key.to_string()),
            MemStorageEntry {
                version: 1,
                cas_framed: false,
                payload: data.to_vec(),
            },
        );
    }

    /// 当前存有条目数。
    pub fn len(&self) -> usize {
        lock(&self.data).len()
    }

    /// 存储是否为空。
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl PluginStorage for MemoryStorage {
    fn read(&self, plugin_id: &str, key: &str) -> Result<Option<Vec<u8>>, PluginError> {
        let map = lock(&self.data);
        let Some(entry) = map.get(&(plugin_id.to_string(), key.to_string())) else {
            return Ok(None);
        };
        if key.starts_with("mem.") && entry.cas_framed {
            Ok(Some(zenpie_plugins_kit::net::cas_pack(
                entry.version,
                &entry.payload,
            )))
        } else {
            Ok(Some(entry.payload.clone()))
        }
    }

    fn write(&self, plugin_id: &str, key: &str, data: &[u8]) -> Result<(), PluginError> {
        let (expected_ver, cas_framed, payload) = if key.starts_with("mem.")
            && data.len() >= zenpie_plugins_kit::net::CAS_MAGIC.len()
            && &data[..8] == zenpie_plugins_kit::net::CAS_MAGIC
        {
            if data.len() < 16 {
                return Err(PluginError::invalid_input(
                    "易失存储 CAS 帧长度不足 16 字节",
                ));
            }
            let (ver, rest) = zenpie_plugins_kit::net::cas_unpack(data);
            (Some(ver), true, rest)
        } else {
            (None, false, data)
        };
        let mut map = lock(&self.data);
        let k = (plugin_id.to_string(), key.to_string());
        let actual_ver = map.get(&k).map_or(0, |e| e.version);
        if let Some(expected) = expected_ver
            && actual_ver != expected
        {
            return Err(PluginError::new(
                zenpie_host::bus::ErrorCode::StateMismatch,
                "易失存储键并发版本冲突",
            ));
        }
        let next_ver = actual_ver.wrapping_add(1).max(1);
        map.insert(
            k,
            MemStorageEntry {
                version: next_ver,
                cas_framed,
                payload: payload.to_vec(),
            },
        );
        Ok(())
    }

    fn delete(&self, plugin_id: &str, key: &str) -> Result<(), PluginError> {
        lock(&self.data).remove(&(plugin_id.to_string(), key.to_string()));
        Ok(())
    }
}

/// 记录到的一条出站请求。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sent {
    /// HTTP 方法。
    pub method: String,
    /// 请求 URL。
    pub url: String,
    /// 请求头。
    pub headers: Vec<(String, String)>,
    /// 请求体字节。
    pub body: Vec<u8>,
}

impl Sent {
    /// 大小写不敏感地取一个请求头。
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// 把请求体解析为 JSON。
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).expect("请求体应为合法 JSON")
    }
}

/// 交回网关的上游响应（响应体已取走）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    /// HTTP 状态码。
    pub status: u16,
    /// 响应头。
    pub headers: Vec<(String, String)>,
    /// 响应体字节。
    pub body: Vec<u8>,
}

impl Response {
    /// 大小写不敏感地取一个响应头。
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// 预设给插件的上游响应。
#[derive(Debug, Clone)]
pub struct Reply {
    /// HTTP 状态码。
    pub status: u16,
    headers: Vec<(String, Vec<u8>)>,
    chunks: Vec<Vec<u8>>,
    delay: Option<Duration>,
}

impl Reply {
    /// 以若干分块作为响应体。
    pub fn raw(status: u16, chunks: &[&[u8]]) -> Self {
        Self {
            status,
            headers: Vec::new(),
            chunks: chunks.iter().map(|c| c.to_vec()).collect(),
            delay: None,
        }
    }

    /// `200 OK` + 原始字节。
    pub fn ok(body: Vec<u8>) -> Self {
        Self::raw(200, &[&body])
    }

    /// JSON 响应。
    pub fn json(status: u16, body: &Value) -> Self {
        Self::raw(status, &[&serde_json::to_vec(body).expect("json")])
            .with_header("content-type", "application/json")
    }

    /// `200 OK` 的 SSE 流：每条事件一个分块。
    pub fn sse(events: &[&str]) -> Self {
        Self {
            status: 200,
            headers: Vec::new(),
            chunks: events.iter().map(|e| e.as_bytes().to_vec()).collect(),
            delay: None,
        }
        .with_header("content-type", "text/event-stream")
    }

    /// 追加一个响应头。
    pub fn with_header(mut self, name: &str, value: &str) -> Self {
        self.headers
            .push((name.to_string(), value.as_bytes().to_vec()));
        self
    }

    /// 模拟上游响应延迟（供并发锁竞争端到端测试使用）。
    pub fn with_delay(mut self, delay: Duration) -> Self {
        self.delay = Some(delay);
        self
    }

    /// 完整的响应体字节。
    pub fn body(&self) -> Vec<u8> {
        self.chunks.concat()
    }
}

/// 按放入顺序应答的假传输；每条请求都记下来。
#[derive(Clone, Default)]
pub struct FakeHttp {
    sent: Arc<Mutex<Vec<Sent>>>,
    replies: Arc<Mutex<VecDeque<Result<Reply, PluginError>>>>,
}

impl FakeHttp {
    /// 预设下一条响应。
    pub fn push(&self, reply: Reply) {
        lock(&self.replies).push_back(Ok(reply));
    }

    /// 让下一条请求在传输层失败。
    pub fn push_error(&self, err: PluginError) {
        lock(&self.replies).push_back(Err(err));
    }

    /// 插件已经发出的请求。
    pub fn sent(&self) -> Vec<Sent> {
        lock(&self.sent).clone()
    }
}

impl HttpTransport for FakeHttp {
    fn send(
        &self,
        req: OutboundRequest,
    ) -> BoxFuture<'static, Result<InboundResponse, PluginError>> {
        let this = self.clone();
        Box::pin(async move {
            let body = match req.body {
                Some(body) => body.collect().await?,
                None => Vec::new(),
            };
            let headers = req
                .headers
                .iter()
                .map(|(n, v)| (n.clone(), String::from_utf8_lossy(v).into_owned()))
                .collect();
            lock(&this.sent).push(Sent {
                method: req.method,
                url: req.url,
                headers,
                body,
            });
            let reply = lock(&this.replies)
                .pop_front()
                .ok_or_else(|| PluginError::internal("FakeHttp 没有预设的响应"))??;
            if let Some(delay) = reply.delay {
                tokio::time::sleep(delay).await;
            }
            let body = reply.body();
            Ok(InboundResponse {
                status: reply.status,
                headers: reply.headers,
                body: Body::from_bytes(body),
            })
        })
    }
}

/// 运行期用户授权域名表（模拟 `FieldKind::AllowHosts`）。
#[derive(Clone, Default)]
pub struct MemoryHostGrants {
    hosts: Arc<Mutex<BTreeMap<String, Vec<String>>>>,
}

impl MemoryHostGrants {
    /// 为指定插件设置运行期授权的出站主机列表。
    pub fn set(&self, plugin_id: &str, hosts: &[&str]) {
        lock(&self.hosts).insert(
            plugin_id.to_string(),
            hosts.iter().map(|h| (*h).to_string()).collect(),
        );
    }
}

impl HostGrants for MemoryHostGrants {
    fn granted_hosts(&self, plugin_id: &str) -> Vec<String> {
        lock(&self.hosts)
            .get(plugin_id)
            .cloned()
            .unwrap_or_default()
    }
}

/// 可选的测试夹具宿主策略覆写（用于安全边界测试，如验证无头禁用策略或未声明回环 HTTP 能力）。
#[derive(Debug, Clone, Copy)]
pub struct FixtureOptions {
    /// 宿主是否允许 stdio MCP（对应 `HostServices::allow_stdio_mcp`）。
    pub allow_stdio_mcp: bool,
    /// 可选覆写清单中的 `capabilities.allow_local_http`。
    pub allow_local_http: Option<bool>,
}

impl Default for FixtureOptions {
    fn default() -> Self {
        Self {
            allow_stdio_mcp: true,
            allow_local_http: None,
        }
    }
}

/// 轻量单线程内存 KV 存储（供原生单测模拟插件隔离存储）。
#[derive(Debug, Default)]
pub struct MemStore {
    data: RefCell<BTreeMap<String, Vec<u8>>>,
}

impl MemStore {
    /// 创建空内存存储。
    pub fn new() -> Self {
        Self::default()
    }

    /// 读取键对应的字节。
    pub fn get(&self, key: &str) -> Option<Vec<u8>> {
        self.data.borrow().get(key).cloned()
    }

    /// 写入键对应的字节。
    pub fn set(&self, key: impl Into<String>, val: Vec<u8>) {
        self.data.borrow_mut().insert(key.into(), val);
    }

    /// 删除键。
    pub fn delete(&self, key: &str) {
        self.data.borrow_mut().remove(key);
    }

    /// 当前条目数。
    pub fn len(&self) -> usize {
        self.data.borrow().len()
    }

    /// 是否为空。
    pub fn is_empty(&self) -> bool {
        self.data.borrow().is_empty()
    }
}

/// 一个已加载的插件实例及其宿主服务。
pub struct WasmFixture {
    /// `plugin.toml` 中声明的插件 ID。
    pub plugin_id: String,
    /// 被测插件。
    pub plugin: Arc<WasmPlugin>,
    /// 宿主 KeyPool（真实实现）。
    pub pools: Arc<HostKeyPools>,
    /// KeyPool 的可控时钟：冷却与退避靠它推进。
    pub clock: Arc<ManualClock>,
    /// 假上游。
    pub http: FakeHttp,
    /// 插件隔离内存 KV 存储。
    pub storage: MemoryStorage,
    /// 内存模块设置。
    pub settings: Arc<MemorySettings>,
    /// 运行期额外主机授权。
    pub host_grants: MemoryHostGrants,
    /// 收集到的插件日志与事件（已经过宿主 KeyPool 脱敏）。
    pub logs: Arc<MemorySink>,
}

impl WasmFixture {
    /// 加载插件并注入 `default` 模块设置与初始 KeyPool 凭据。
    pub fn load(
        crate_dir: &Path,
        crate_name: &str,
        keys: &[(&str, &str)],
        module_settings: Value,
    ) -> Self {
        Self::load_with_options(
            crate_dir,
            crate_name,
            keys,
            module_settings,
            FixtureOptions::default(),
        )
    }

    /// 加载插件并允许覆写宿主安全策略或清单能力（供安全边界端到端测试使用）。
    pub fn load_with_options(
        crate_dir: &Path,
        crate_name: &str,
        keys: &[(&str, &str)],
        module_settings: Value,
        options: FixtureOptions,
    ) -> Self {
        Self::load_inner(crate_dir, crate_name, keys, module_settings, options, None)
    }

    /// 加载插件并注入本地只读探测服务（供 Agent 插件真实文件系统 `wasmi` 端到端测试使用）。
    pub fn load_with_local_probe(
        crate_dir: &Path,
        crate_name: &str,
        probe: Arc<dyn LocalProbe>,
    ) -> Self {
        Self::load_inner(
            crate_dir,
            crate_name,
            &[],
            json!({}),
            FixtureOptions::default(),
            Some(probe),
        )
    }

    fn load_inner(
        crate_dir: &Path,
        crate_name: &str,
        keys: &[(&str, &str)],
        module_settings: Value,
        options: FixtureOptions,
        local_probe: Option<Arc<dyn LocalProbe>>,
    ) -> Self {
        let text =
            std::fs::read_to_string(crate_dir.join("plugin.toml")).expect("读取 plugin.toml");
        let mut manifest = Manifest::parse(&text).expect("解析 plugin.toml");
        if let Some(v) = options.allow_local_http {
            manifest.capabilities.allow_local_http = v;
        }
        manifest
            .validate(&HostPolicy::default())
            .expect("plugin.toml 通过 Stage 0 校验");
        let plugin_id = manifest.id.clone();
        let wasm_bytes = compile_plugin_wasm(crate_dir, crate_name);
        let runtime = WasmRuntime::default();
        let module = runtime
            .compile(&wasm_bytes, &manifest)
            .expect("plugin.wasm 通过 Stage 4 校验");
        let pools = Arc::new(HostKeyPools::default());
        let clock = Arc::new(ManualClock::new());
        let mut next_id = BTreeMap::<&str, u64>::new();
        let mut by_pool = BTreeMap::<&str, Vec<(KeySlot, String)>>::new();
        for (pool, secret) in keys {
            let id = next_id.entry(pool).or_insert(0);
            *id += 1;
            by_pool
                .entry(pool)
                .or_default()
                .push((KeySlot::new(KeyId(*id)), (*secret).to_string()));
        }
        for (pool, keys) in by_pool {
            pools.insert(
                &plugin_id,
                pool,
                PoolConfig {
                    strategy: Strategy::Failover,
                    ..PoolConfig::default()
                },
                keys,
                clock.clone(),
            );
        }
        let http = FakeHttp::default();
        let storage = MemoryStorage::new(&plugin_id);
        let settings = Arc::new(MemorySettings::default());
        settings.set(&plugin_id, "default", module_settings);
        let host_grants = MemoryHostGrants::default();
        let logs = Arc::new(MemorySink::default());
        let services = HostServices {
            http: Some(Arc::new(http.clone())),
            http_private: Some(Arc::new(http.clone())),
            keypools: Some(pools.clone()),
            settings: Some(settings.clone()),
            storage: Some(Arc::new(storage.clone())),
            host_grants: Some(Arc::new(host_grants.clone())),
            logs: Some(logs.clone()),
            events: Some(logs.clone()),
            local_probe,
            allow_stdio_mcp: options.allow_stdio_mcp,
            ..HostServices::default()
        };
        let plugin = runtime.plugin(module, &manifest, services);
        Self {
            plugin_id,
            plugin,
            pools,
            clock,
            http,
            storage,
            settings,
            host_grants,
            logs,
        }
    }

    /// 在运行期授权插件访问额外出站主机（对应 `FieldKind::AllowHosts`）。
    pub fn grant_hosts(&self, hosts: &[&str]) {
        self.host_grants.set(&self.plugin_id, hosts);
    }

    /// 在运行期为一个 KeyPool 写入一组凭据。
    pub fn set_pool(&self, pool: &str, secrets: &[&str]) {
        let keys = secrets
            .iter()
            .enumerate()
            .map(|(i, s)| (KeySlot::new(KeyId((i + 1) as u64)), (*s).to_string()))
            .collect();
        self.pools.insert(
            &self.plugin_id,
            pool,
            PoolConfig {
                strategy: Strategy::Failover,
                ..PoolConfig::default()
            },
            keys,
            self.clock.clone(),
        );
    }

    /// 在运行期更新插件模块设置。
    pub fn set_settings(&self, module: &str, value: Value) {
        self.settings.set(&self.plugin_id, module, value);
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

    /// `provider` 接口的导出函数。
    pub async fn provider(&self, function: &str, args: Value) -> Result<Value, PluginError> {
        self.call("provider", function, args).await
    }

    /// `agent` 接口的导出函数。
    pub async fn agent(&self, function: &str, args: Value) -> Result<Value, PluginError> {
        self.call("agent", function, args).await
    }

    /// `observer` 接口的导出函数。
    pub async fn observer(&self, function: &str, args: Value) -> Result<Value, PluginError> {
        self.call("observer", function, args).await
    }

    /// 按网关的方式调用 `provider.call`（`POST`）。
    pub async fn inference(
        &self,
        provider: &str,
        cred: Value,
        path: &str,
        headers: &[(&str, &str)],
        body: &[u8],
    ) -> Result<Response, PluginError> {
        self.inference_with_method("POST", provider, cred, path, headers, body)
            .await
    }

    /// 按指定 HTTP 方法调用 `provider.call`。
    pub async fn inference_with_method(
        &self,
        method: &str,
        provider: &str,
        cred: Value,
        path: &str,
        headers: &[(&str, &str)],
        body: &[u8],
    ) -> Result<Response, PluginError> {
        let headers: Vec<Value> = headers.iter().map(|(n, v)| header(n, v)).collect();
        let out = self
            .plugin
            .call_with_bodies(
                &CallContext::host(),
                "provider",
                "call",
                vec![Body::from_bytes(body.to_vec())],
                |handles| {
                    serde_json::to_vec(&json!({
                        "provider-id": provider,
                        "cred": cred,
                        "now-unix-secs": 1_000,
                        "req": {
                            "method": method, "url": path, "headers": headers,
                            "body": handles[0], "timeout-ms": 600_000,
                        },
                    }))
                    .expect("json")
                },
            )
            .await
            .expect("导出调用不应陷阱");
        if let Some(value) = out.value.clone() {
            unwrap_result(value)?;
        }
        Ok(take_body(&out).await)
    }

    /// 池内各 Key 的健康状态。
    pub fn health(&self, pool: &str) -> Vec<Health> {
        self.pools
            .snapshot(&self.plugin_id, pool)
            .iter()
            .map(KeySlot::health)
            .collect()
    }

    /// 池里第一把 Key 的剩余冷却时长（不在冷却中为 `None`）。
    pub fn cooldown_left(&self, pool: &str) -> Option<Duration> {
        self.pools.snapshot(&self.plugin_id, pool)[0]
            .cooldown_until()
            .map(|until| until.duration_since(self.clock.now()))
    }
}

/// 取走 `provider.call` 返回值里的响应体，并断言没有残留句柄。
async fn take_body(out: &CallOutput) -> Response {
    let resp = &out.value.as_ref().expect("call 有返回值")["ok"];
    let status = resp["status"].as_u64().expect("status") as u16;
    let headers = resp["headers"]
        .as_array()
        .expect("headers")
        .iter()
        .map(|h| {
            let name = h["name"].as_str().expect("name").to_string();
            let value = b64_decode(h["value"].as_str().expect("value")).expect("base64");
            (name, String::from_utf8(value).expect("响应头是 UTF-8"))
        })
        .collect();
    let handle = resp["body"].as_u64().expect("body handle") as u32;
    let body = out
        .take_body(handle)
        .expect("响应体句柄")
        .collect()
        .await
        .expect("响应体无错误");
    assert_eq!(out.live_handles(), 0, "取走响应体后不应残留句柄");
    Response {
        status,
        headers,
        body,
    }
}

/// 在插件集成测试（`tests/wasm.rs`）中定义绑定当前 crate 的 `Fixture` 包装类型。
#[macro_export]
macro_rules! define_fixture {
    () => {
        struct Fixture($crate::WasmFixture);

        impl Fixture {
            fn new(keys: &[(&str, &str)]) -> Self {
                Self::with_settings(keys, serde_json::json!({}))
            }

            fn with_settings(keys: &[(&str, &str)], module_settings: serde_json::Value) -> Self {
                Self($crate::WasmFixture::load(
                    std::path::Path::new(env!("CARGO_MANIFEST_DIR")),
                    env!("CARGO_PKG_NAME"),
                    keys,
                    module_settings,
                ))
            }
        }

        impl std::ops::Deref for Fixture {
            type Target = $crate::WasmFixture;
            fn deref(&self) -> &Self::Target {
                &self.0
            }
        }
    };
}

/// 为 Agent 插件定义 Stage 4 `wasmi` 测试夹具（同 `define_fixture!`）。
#[macro_export]
macro_rules! define_agent_fixture {
    () => {
        $crate::define_fixture!();
    };
}

/// 校验 Provider 插件的通用 Stage 4 契约：ABI、`list-providers`、`ui-decl#describe/render-view` 与未知动作拒绝。
#[macro_export]
macro_rules! assert_provider_stage4_contract {
    ($fx:expr, $expected_ids:expr) => {{
        let abi = $fx.plugin.module().abi();
        assert_eq!(abi.abi, "1.0");
        assert!(abi.worlds.iter().any(|w| w == "provider-plugin"));

        let listed = $fx
            .provider("list-providers", serde_json::json!({}))
            .await
            .expect("list-providers");
        let items = listed.as_array().expect("providers array");
        let got_ids: Vec<&str> = items
            .iter()
            .filter_map(|p| p.get("id").and_then(serde_json::Value::as_str))
            .collect();
        let want_ids: &[&str] = $expected_ids;
        assert_eq!(got_ids, want_ids, "list-providers id mismatch");
        for item in items {
            assert!(
                item.get("default_base_url")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|s| !s.is_empty()),
                "provider `{}` missing default_base_url",
                item["id"]
            );
            assert!(
                item.get("brand_label")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|s| !s.is_empty()),
                "provider `{}` missing brand_label",
                item["id"]
            );
            assert!(
                item.get("auth_methods")
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(|a| !a.is_empty()),
                "provider `{}` missing auth_methods",
                item["id"]
            );
        }

        let described = $fx
            .call("ui-decl", "describe", serde_json::json!({}))
            .await
            .expect("describe");
        let rendered = $fx
            .call("ui-decl", "render-view", serde_json::json!({}))
            .await
            .expect("render-view");
        assert_eq!(rendered, described, "render-view must match describe");

        let unknown = $fx
            .call(
                "ui-decl",
                "invoke-action",
                serde_json::json!({"action": "__unknown_audit_probe__"}),
            )
            .await
            .expect_err("unknown action should fail");
        assert_eq!(unknown.code.as_wit(), "unsupported");
        listed
    }};
}

/// 校验 Agent 插件的通用 Stage 4 契约：ABI、`list-agents`、`ui-decl#describe`、`plan-sync` 与 `plan-unsync`。
#[macro_export]
macro_rules! assert_agent_stage4_contract {
    ($fx:expr, $expected_agent_id:expr, $expected_plugin_id:expr) => {{
        let abi = $fx.plugin.module().abi();
        assert_eq!(abi.abi, "1.0");
        assert!(abi.worlds.iter().any(|w| w == "agent-plugin"));

        let listed = $fx
            .agent("list-agents", serde_json::json!({}))
            .await
            .expect("list-agents");
        assert_eq!(listed[0]["id"], $expected_agent_id);
        assert!(
            listed[0]
                .get("label")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|s| !s.is_empty())
        );
        assert!(listed[0].get("rules_paths").and_then(serde_json::Value::as_array).is_some());
        assert!(listed[0].get("probe_paths").and_then(serde_json::Value::as_array).is_some());

        let described = $fx
            .call("ui-decl", "describe", serde_json::json!({}))
            .await
            .expect("describe");
        let rendered = $fx
            .call("ui-decl", "render-view", serde_json::json!({}))
            .await
            .expect("render-view");
        assert_eq!(rendered, described);

        let sync_plan = $fx
            .agent(
                "plan-sync",
                serde_json::json!({
                    "input": {
                        "scope": "global",
                        "gateway": {
                            "base_url": "http://127.0.0.1:3625",
                            "api_key": "zpk_stage4_test",
                            "models": ["claude-sonnet-4"]
                        }
                    }
                }),
            )
            .await
            .expect("plan-sync");
        assert_eq!(sync_plan["agent"], $expected_plugin_id);
        assert!(
            sync_plan["operations"]
                .as_array()
                .is_some_and(|ops| !ops.is_empty())
        );

        let unsync_plan = $fx
            .agent(
                "plan-unsync",
                serde_json::json!({"input": {"scope": "global"}}),
            )
            .await
            .expect("plan-unsync");
        assert_eq!(unsync_plan["agent"], $expected_plugin_id);
        listed
    }};
}
