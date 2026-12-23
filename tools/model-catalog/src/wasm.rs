//! Wasm 运行期绑定：流式 `http-send` + `body-read-chunk` 解析、`storage` 持久化与 `ui-decl` 动作分发。

use std::cell::RefCell;
use std::io::{self, Read};
use std::rc::Rc;

use serde_json::{Value, json};
use zenpie_plugin::guest::host;
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::wasm::settings;
use zenpie_plugins_kit::{
    action_call, header, header_value, parse_http_date_secs, parse_utc_datetime_to_rfc3339, str_of,
};

use crate::catalog::{
    CatalogIo, HttpStreamOutcome, IndexedCatalog, MODELS_DEV_URL, catalog_status, load_catalog,
    load_meta, query_model_prices, refresh_catalog,
};
use crate::enrich::enrich_catalog_with_index;
use crate::parser::parse_models_dev_reader;
use crate::{PLUGIN_VERSION, backend_info_json, describe_ui, discover_tools_response};

const STREAM_BUF_BYTES: usize = 16 * 1024;
const ERROR_PREVIEW_BYTES: usize = 512;

type CachedCatalogEntry = (u64, Option<String>, Rc<IndexedCatalog>);

thread_local! {
    /// 缓存已构建倒排索引的目录，避免重复 `model-catalog-enrich` 反复读盘与反序列化。
    static CACHED_CATALOG: RefCell<Option<CachedCatalogEntry>> = const { RefCell::new(None) };
}

fn load_cached_indexed_catalog(io: &dyn CatalogIo) -> Option<Rc<IndexedCatalog>> {
    let meta = load_meta(io);
    if !meta.populated() {
        CACHED_CATALOG.with_borrow_mut(|slot| *slot = None);
        return None;
    }
    CACHED_CATALOG.with_borrow_mut(|slot| {
        if let Some((fetched_at, etag, indexed)) = slot.as_ref()
            && *fetched_at == meta.fetched_at
            && *etag == meta.etag
        {
            return Some(Rc::clone(indexed));
        }
        let parsed = load_catalog(io)?;
        let indexed = Rc::new(IndexedCatalog::new(parsed));
        *slot = Some((meta.fetched_at, meta.etag, Rc::clone(&indexed)));
        Some(indexed)
    })
}

struct BodyChunkReader {
    handle: u32,
    buf: [u8; STREAM_BUF_BYTES],
    pos: usize,
    len: usize,
    eof: bool,
    dropped: bool,
    last_err: Option<PluginError>,
}

impl BodyChunkReader {
    fn new(handle: u32) -> Self {
        Self {
            handle,
            buf: [0u8; STREAM_BUF_BYTES],
            pos: 0,
            len: 0,
            eof: false,
            dropped: false,
            last_err: None,
        }
    }

    fn close(&mut self) {
        if !self.dropped {
            host::body_drop(self.handle);
            self.dropped = true;
        }
    }
}

impl Drop for BodyChunkReader {
    fn drop(&mut self) {
        self.close();
    }
}

impl Read for BodyChunkReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        while self.pos >= self.len {
            if self.eof {
                return Ok(0);
            }
            match host::body_read_chunk(self.handle, &mut self.buf) {
                Ok(Some(n)) if n > 0 => {
                    self.pos = 0;
                    self.len = n;
                }
                Ok(Some(_)) => {}
                Ok(None) => {
                    self.eof = true;
                    return Ok(0);
                }
                Err(e) => {
                    self.last_err = Some(e.clone());
                    return Err(io::Error::other(e.message));
                }
            }
        }
        let avail = self.len - self.pos;
        let copy_n = avail.min(out.len());
        out[..copy_n].copy_from_slice(&self.buf[self.pos..self.pos + copy_n]);
        self.pos += copy_n;
        Ok(copy_n)
    }
}

fn parse_http_date_unix(headers: &Value) -> Option<u64> {
    let raw = header_value(headers, "date")?;
    if let Some(secs) = parse_http_date_secs(&raw)
        && secs > 0
    {
        return u64::try_from(secs).ok();
    }
    let rfc = parse_utc_datetime_to_rfc3339(&raw)?;
    let bytes = rfc.as_bytes();
    if bytes.len() < 19 {
        return None;
    }
    let y: i64 = rfc[0..4].parse().ok()?;
    let m: i64 = rfc[5..7].parse().ok()?;
    let d: i64 = rfc[8..10].parse().ok()?;
    let hh: i64 = rfc[11..13].parse().ok()?;
    let mm: i64 = rfc[14..16].parse().ok()?;
    let ss: i64 = rfc[17..19].parse().ok()?;
    let secs = zenpie_plugins_kit::days_from_civil(y, m, d) * 86_400 + hh * 3_600 + mm * 60 + ss;
    u64::try_from(secs).ok()
}

struct WasmCatalogIo;

impl CatalogIo for WasmCatalogIo {
    fn fetch_models_dev_stream(
        &self,
        etag: Option<&str>,
        timeout_ms: u32,
    ) -> Result<HttpStreamOutcome, PluginError> {
        let ua = format!("ZenPie-Model-Catalog/{PLUGIN_VERSION}");
        let mut headers = vec![
            header("accept", "application/json"),
            header("user-agent", &ua),
        ];
        if let Some(tag) = etag.map(str::trim).filter(|s| !s.is_empty()) {
            headers.push(header("if-none-match", tag));
        }
        let resp = host::http_send(&json!({
            "method": "GET",
            "url": MODELS_DEV_URL,
            "headers": headers,
            "body": Value::Null,
            "timeout-ms": timeout_ms,
        }))?;
        let status = resp.get("status").and_then(Value::as_u64).unwrap_or(0) as u16;
        let resp_headers = resp.get("headers").unwrap_or(&Value::Null);
        let resp_etag = header_value(resp_headers, "etag");
        let date_secs = parse_http_date_unix(resp_headers);
        let body_handle = resp.get("body").and_then(Value::as_u64).unwrap_or(0) as u32;

        if status == 304 {
            if body_handle != 0 {
                host::body_drop(body_handle);
            }
            return Ok(HttpStreamOutcome::NotModified {
                etag: resp_etag,
                date_secs,
            });
        }
        if !(200..300).contains(&status) {
            let mut preview = Vec::new();
            if body_handle != 0 {
                let mut tmp = [0u8; ERROR_PREVIEW_BYTES];
                if let Ok(Some(n)) = host::body_read_chunk(body_handle, &mut tmp) {
                    preview.extend_from_slice(&tmp[..n]);
                }
                host::body_drop(body_handle);
            }
            let snippet = String::from_utf8_lossy(&preview);
            let detail = if snippet.trim().is_empty() {
                format!("models.dev HTTP {status}")
            } else {
                format!("models.dev HTTP {status}: {}", snippet.trim())
            };
            return Err(PluginError::internal(detail));
        }

        if body_handle == 0 {
            return Err(PluginError::internal("models.dev 返回空响应体句柄"));
        }
        let mut reader = BodyChunkReader::new(body_handle);
        let parsed = parse_models_dev_reader(&mut reader);
        let read_err = reader.last_err.take();
        reader.close();
        if let Some(err) = read_err {
            return Err(err);
        }
        let catalog =
            parsed.map_err(|e| PluginError::internal(format!("流式解析 models.dev 失败：{e}")))?;
        Ok(HttpStreamOutcome::Catalog {
            etag: resp_etag,
            date_secs,
            catalog,
        })
    }

    fn storage_read(&self, key: &str) -> Option<Vec<u8>> {
        host::storage_read(key).ok().flatten()
    }

    fn storage_write(&self, key: &str, data: &[u8]) -> Result<(), PluginError> {
        host::storage_write(key, data)
    }
}

pub fn discover_tools(_args: Value) -> Option<Value> {
    result(Ok(discover_tools_response()))
}

pub fn load_tool_schema(args: Value) -> Option<Value> {
    let tool = str_of(&args, "tool").trim();
    result(Err(PluginError::unsupported(format!(
        "tools-model-catalog 不提供 MCP 工具 `{tool}`"
    ))))
}

pub fn call_tool(args: Value) -> Option<Value> {
    let tool = str_of(&args, "tool").trim();
    result(Err(PluginError::unsupported(format!(
        "tools-model-catalog 不提供 MCP 工具 `{tool}`"
    ))))
}

pub fn ui_describe(_args: Value) -> Option<Value> {
    let io = WasmCatalogIo;
    let mod_settings = settings("default");
    let meta = load_meta(&io);
    let desc = describe_ui(&mod_settings, &meta);
    result(serde_json::to_value(desc).map_err(|e| PluginError::internal(e.to_string())))
}

pub fn invoke_action(args: Value) -> Option<Value> {
    let (call, action) = action_call(&args);
    let mod_settings = settings("default");
    let io = WasmCatalogIo;

    match action {
        "model-catalog-info" => result(Ok(backend_info_json())),
        "model-catalog-refresh" => {
            let res = refresh_catalog(&io, call, &mod_settings);
            if let Ok(ref val) = res {
                if val.get("refreshed").and_then(Value::as_bool) == Some(true) {
                    CACHED_CATALOG.with_borrow_mut(|slot| *slot = None);
                } else if val.get("not_modified").and_then(Value::as_bool) == Some(true) {
                    let fetched_at = val.get("fetched_at").and_then(Value::as_u64).unwrap_or(0);
                    let etag = val.get("etag").and_then(Value::as_str).map(str::to_string);
                    CACHED_CATALOG.with_borrow_mut(|slot| {
                        if let Some((cached_at, cached_etag, _)) = slot.as_mut() {
                            *cached_at = fetched_at;
                            *cached_etag = etag;
                        }
                    });
                }
            }
            result(res)
        }
        "model-catalog-enrich" => {
            let indexed = load_cached_indexed_catalog(&io);
            result(enrich_catalog_with_index(indexed.as_deref(), call))
        }
        "model-catalog-status" => result(Ok(catalog_status(&io, call, &mod_settings))),
        "model-catalog-pricing" => {
            let indexed = load_cached_indexed_catalog(&io);
            result(Ok(query_model_prices(indexed.as_deref(), &call)))
        }
        other => result(Err(PluginError::unsupported(format!(
            "tools-model-catalog 不支持动作 `{other}`"
        )))),
    }
}
