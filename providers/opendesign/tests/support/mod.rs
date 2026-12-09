//! `tests/wasm.rs` 的夹具：真实 `plugin.wasm` + 假 HTTP 传输 + 内存隔离存储 + 真实 KeyPool。

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use serde_json::{Value, json};
use zenpie_core::{Clock, Health, KeyId, KeySlot, ManualClock, PoolConfig, Strategy};
use zenpie_host::bus::{BoxFuture, CallContext, PluginError};
use zenpie_host::wasm::{
    Body, CallOutput, HostKeyPools, HostServices, HttpTransport, InboundResponse, MemorySettings,
    OutboundRequest, PluginStorage, WasmPlugin, WasmRuntime, unwrap_result,
};
use zenpie_host::{HostPolicy, Manifest};
use zenpie_plugins_kit::{b64_decode, header};

/// 与 `plugin.toml` 的 `id` 一致。
const PLUGIN_ID: &str = "provider-opendesign";

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// 按需把本 crate 编译成 `wasm32-unknown-unknown`，进程内只编译一次（之后由 cargo 按指纹增量）。
pub fn plugin_wasm() -> &'static [u8] {
    static WASM: OnceLock<Vec<u8>> = OnceLock::new();
    WASM.get_or_init(|| {
        let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let workspace = crate_dir.join("../..");
        let target_root = std::env::var_os("CARGO_TARGET_DIR")
            .map_or_else(|| workspace.join("target"), PathBuf::from);
        let target_dir = target_root.join("provider-opendesign-wasm");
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
            "plugin.wasm 编译失败（需要 `rustup target add wasm32-unknown-unknown`）：\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let wasm = target_dir.join("wasm32-unknown-unknown/release/provider_opendesign.wasm");
        std::fs::read(&wasm).unwrap_or_else(|e| panic!("读取 {} 失败：{e}", wasm.display()))
    })
}

type StorageMap = BTreeMap<(String, String), Vec<u8>>;

/// 进程内隔离 KV 存储（测试 OAuth 设备授权会话暂存与清理）。
#[derive(Clone, Default)]
pub struct MemoryStorage {
    data: Arc<Mutex<StorageMap>>,
}

impl MemoryStorage {
    /// 当前存有条目数（用于断言清理完成）。
    pub fn len(&self) -> usize {
        lock(&self.data).len()
    }
}

impl PluginStorage for MemoryStorage {
    fn read(&self, plugin_id: &str, key: &str) -> Result<Option<Vec<u8>>, PluginError> {
        Ok(lock(&self.data)
            .get(&(plugin_id.to_string(), key.to_string()))
            .cloned())
    }

    fn write(&self, plugin_id: &str, key: &str, data: &[u8]) -> Result<(), PluginError> {
        lock(&self.data).insert((plugin_id.to_string(), key.to_string()), data.to_vec());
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
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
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

    /// 将请求体解析为 JSON。
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).expect("请求体应为合法 JSON")
    }
}

/// 交回网关的上游响应（响应体已取走）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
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
    pub status: u16,
    headers: Vec<(String, Vec<u8>)>,
    chunks: Vec<Vec<u8>>,
}

impl Reply {
    pub fn raw(status: u16, chunks: &[&[u8]]) -> Self {
        Self {
            status,
            headers: Vec::new(),
            chunks: chunks.iter().map(|c| c.to_vec()).collect(),
        }
    }

    pub fn ok(body: Vec<u8>) -> Self {
        Self::raw(200, &[&body])
    }

    pub fn json(status: u16, body: &Value) -> Self {
        Self::raw(status, &[&serde_json::to_vec(body).expect("json")])
            .with_header("content-type", "application/json")
    }

    pub fn sse(events: &[&str]) -> Self {
        Self {
            status: 200,
            headers: Vec::new(),
            chunks: events.iter().map(|e| e.as_bytes().to_vec()).collect(),
        }
        .with_header("content-type", "text/event-stream")
    }

    pub fn with_header(mut self, name: &str, value: &str) -> Self {
        self.headers
            .push((name.to_string(), value.as_bytes().to_vec()));
        self
    }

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
    pub fn push(&self, reply: Reply) {
        lock(&self.replies).push_back(Ok(reply));
    }

    pub fn push_error(&self, err: PluginError) {
        lock(&self.replies).push_back(Err(err));
    }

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
            let body = reply.body();
            Ok(InboundResponse {
                status: reply.status,
                headers: reply.headers,
                body: Body::from_bytes(body),
            })
        })
    }
}

/// 一个已加载的插件实例及其宿主服务。
pub struct Fixture {
    pub plugin: Arc<WasmPlugin>,
    pub pools: Arc<HostKeyPools>,
    pub clock: Arc<ManualClock>,
    pub http: FakeHttp,
    pub storage: MemoryStorage,
}

impl Fixture {
    pub fn new(keys: &[(&str, &str)]) -> Self {
        Self::with_settings(keys, json!({}))
    }

    pub fn with_settings(keys: &[(&str, &str)], module_settings: Value) -> Self {
        let manifest = manifest();
        manifest
            .validate(&HostPolicy::default())
            .expect("plugin.toml 通过 Stage 0 校验");
        let runtime = WasmRuntime::default();
        let module = runtime
            .compile(plugin_wasm(), &manifest)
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
                PLUGIN_ID,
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
        let storage = MemoryStorage::default();
        let settings = Arc::new(MemorySettings::default());
        settings.set(PLUGIN_ID, "default", module_settings);
        let services = HostServices {
            http: Some(Arc::new(http.clone())),
            keypools: Some(pools.clone()),
            settings: Some(settings),
            storage: Some(Arc::new(storage.clone())),
            ..HostServices::default()
        };
        let plugin = runtime.plugin(module, &manifest, services);
        Self {
            plugin,
            pools,
            clock,
            http,
            storage,
        }
    }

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

    pub async fn provider(&self, function: &str, args: Value) -> Result<Value, PluginError> {
        self.call("provider", function, args).await
    }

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

    pub fn health(&self, pool: &str) -> Vec<Health> {
        self.pools
            .snapshot(PLUGIN_ID, pool)
            .iter()
            .map(KeySlot::health)
            .collect()
    }

    pub fn cooldown_left(&self, pool: &str) -> Option<Duration> {
        self.pools.snapshot(PLUGIN_ID, pool)[0]
            .cooldown_until()
            .map(|until| until.duration_since(self.clock.now()))
    }
}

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

fn manifest() -> Manifest {
    let text = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("plugin.toml"))
        .expect("读取 plugin.toml");
    Manifest::parse(&text).expect("解析 plugin.toml")
}
