//! 纯 Rust、零外部依赖的 AWS EventStream (`application/vnd.amazon.eventstream`)
//! 增量二进制帧解码器与测试帧编码器。
//!
//! 帧格式（大端序）：
//! `[total_len: u32][headers_len: u32][prelude_crc: u32][headers: headers_len][payload: N][msg_crc: u32]`
//! 其中 `total_len >= 16` 且 `headers_len + 16 <= total_len`。

use std::collections::BTreeMap;

use zenpie_plugin::PluginError;

const MIN_FRAME_LEN: usize = 16;
const MAX_FRAME_LEN: usize = 16 * 1024 * 1024;

/// 单个解码后的 AWS EventStream 帧。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventFrame {
    /// 帧头部键值对（如 `:message-type`、`:event-type`、`:exception-type`、`:content-type`）。
    pub headers: BTreeMap<String, String>,
    /// 原始载荷字节（通常为 UTF-8 JSON）。
    pub payload: Vec<u8>,
}

impl EventFrame {
    /// 读取指定头部字符串值。
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(String::as_str)
    }

    /// 帧的 `:message-type`（常见 `"event"` 或 `"exception"`）。
    pub fn message_type(&self) -> Option<&str> {
        self.header(":message-type")
    }

    /// 帧的 `:event-type`（如 `"assistantResponseEvent"`、`"toolUseEvent"`）。
    pub fn event_type(&self) -> Option<&str> {
        self.header(":event-type")
    }
}

/// 增量二进制流解码器：按任意分片喂入字节，实时吐出完整 [`EventFrame`]。
#[derive(Debug, Default)]
pub struct EventStreamDecoder {
    buf: Vec<u8>,
}

impl EventStreamDecoder {
    /// 创建空解码器。
    pub fn new() -> Self {
        Self { buf: Vec::new() }
    }

    /// 喂入一段新收到的字节并返回本批解析出的所有完整帧。
    pub fn push(&mut self, chunk: &[u8]) -> Result<Vec<EventFrame>, PluginError> {
        if !chunk.is_empty() {
            self.buf.extend_from_slice(chunk);
        }
        let mut frames = Vec::new();
        while self.buf.len() >= 12 {
            let total_len =
                u32::from_be_bytes([self.buf[0], self.buf[1], self.buf[2], self.buf[3]]) as usize;
            let headers_len =
                u32::from_be_bytes([self.buf[4], self.buf[5], self.buf[6], self.buf[7]]) as usize;
            let prelude_crc =
                u32::from_be_bytes([self.buf[8], self.buf[9], self.buf[10], self.buf[11]]);

            if !(MIN_FRAME_LEN..=MAX_FRAME_LEN).contains(&total_len) {
                return Err(PluginError::internal(format!(
                    "AWS EventStream 帧长度非法：{total_len}"
                )));
            }
            if headers_len + MIN_FRAME_LEN > total_len {
                return Err(PluginError::internal(format!(
                    "AWS EventStream 头部长度 {headers_len} 超出帧总长 {total_len}"
                )));
            }
            let expected_prelude_crc = crc32_ieee(&self.buf[..8]);
            if prelude_crc != expected_prelude_crc {
                return Err(PluginError::internal(
                    "AWS EventStream 帧前导 CRC32 校验失败",
                ));
            }
            if self.buf.len() < total_len {
                break;
            }

            let frame_bytes = &self.buf[..total_len];
            let msg_crc = u32::from_be_bytes([
                frame_bytes[total_len - 4],
                frame_bytes[total_len - 3],
                frame_bytes[total_len - 2],
                frame_bytes[total_len - 1],
            ]);
            let expected_msg_crc = crc32_ieee(&frame_bytes[..total_len - 4]);
            if msg_crc != expected_msg_crc {
                return Err(PluginError::internal("AWS EventStream 帧尾 CRC32 校验失败"));
            }

            let headers_slice = &frame_bytes[12..12 + headers_len];
            let payload_slice = &frame_bytes[12 + headers_len..total_len - 4];
            let headers = parse_headers(headers_slice)?;
            frames.push(EventFrame {
                headers,
                payload: payload_slice.to_vec(),
            });
            self.buf.drain(..total_len);
        }
        Ok(frames)
    }

    /// 是否仍有未凑齐的残余字节。
    pub fn has_pending_bytes(&self) -> bool {
        !self.buf.is_empty()
    }
}

fn parse_headers(mut slice: &[u8]) -> Result<BTreeMap<String, String>, PluginError> {
    let mut map = BTreeMap::new();
    while !slice.is_empty() {
        let name_len = slice[0] as usize;
        if slice.len() < 1 + name_len + 1 {
            return Err(PluginError::internal("AWS EventStream 头部名称截断"));
        }
        let name = String::from_utf8_lossy(&slice[1..1 + name_len]).into_owned();
        let val_type = slice[1 + name_len];
        slice = &slice[1 + name_len + 1..];
        match val_type {
            // bool true / bool false (0 bytes)
            0 => {
                map.insert(name, "true".to_string());
            }
            1 => {
                map.insert(name, "false".to_string());
            }
            // byte (1 byte)
            2 => {
                if slice.is_empty() {
                    return Err(PluginError::internal("AWS EventStream byte 头部截断"));
                }
                slice = &slice[1..];
            }
            // short (2 bytes)
            3 => {
                if slice.len() < 2 {
                    return Err(PluginError::internal("AWS EventStream short 头部截断"));
                }
                slice = &slice[2..];
            }
            // int (4 bytes)
            4 => {
                if slice.len() < 4 {
                    return Err(PluginError::internal("AWS EventStream int 头部截断"));
                }
                slice = &slice[4..];
            }
            // long / timestamp (8 bytes)
            5 | 8 => {
                if slice.len() < 8 {
                    return Err(PluginError::internal("AWS EventStream 8 字节头部截断"));
                }
                slice = &slice[8..];
            }
            // bytes / UTF-8 string (u16 BE len + bytes)
            6 | 7 => {
                if slice.len() < 2 {
                    return Err(PluginError::internal("AWS EventStream 字符串头部长度截断"));
                }
                let vlen = u16::from_be_bytes([slice[0], slice[1]]) as usize;
                if slice.len() < 2 + vlen {
                    return Err(PluginError::internal("AWS EventStream 字符串头部内容截断"));
                }
                if val_type == 7 {
                    let val = String::from_utf8_lossy(&slice[2..2 + vlen]).into_owned();
                    map.insert(name, val);
                }
                slice = &slice[2 + vlen..];
            }
            // UUID (16 bytes)
            9 => {
                if slice.len() < 16 {
                    return Err(PluginError::internal("AWS EventStream UUID 头部截断"));
                }
                slice = &slice[16..];
            }
            other => {
                return Err(PluginError::internal(format!(
                    "AWS EventStream 遇到未知头部类型：{other}"
                )));
            }
        }
    }
    Ok(map)
}

/// 构造单个带合法 IEEE CRC32 校验和的 AWS EventStream 二进制帧（供单测与集成测试复用）。
pub fn encode_event_frame(headers: &[(&str, &str)], payload: &[u8]) -> Vec<u8> {
    let mut hdr_bytes = Vec::new();
    for (k, v) in headers {
        let kb = k.as_bytes();
        let vb = v.as_bytes();
        hdr_bytes.push(kb.len() as u8);
        hdr_bytes.extend_from_slice(kb);
        hdr_bytes.push(7); // UTF-8 string
        hdr_bytes.extend_from_slice(&(vb.len() as u16).to_be_bytes());
        hdr_bytes.extend_from_slice(vb);
    }
    let total_len = (16 + hdr_bytes.len() + payload.len()) as u32;
    let headers_len = hdr_bytes.len() as u32;
    let mut frame = Vec::with_capacity(total_len as usize);
    frame.extend_from_slice(&total_len.to_be_bytes());
    frame.extend_from_slice(&headers_len.to_be_bytes());
    let prelude_crc = crc32_ieee(&frame[..8]);
    frame.extend_from_slice(&prelude_crc.to_be_bytes());
    frame.extend_from_slice(&hdr_bytes);
    frame.extend_from_slice(payload);
    let msg_crc = crc32_ieee(&frame);
    frame.extend_from_slice(&msg_crc.to_be_bytes());
    frame
}

/// 标准 IEEE 802.3 CRC32（多项式 `0xEDB88320`，与 AWS EventStream 规范一致）。
fn crc32_ieee(bytes: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}
