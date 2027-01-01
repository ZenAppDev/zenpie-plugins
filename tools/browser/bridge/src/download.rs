//! 录像只在内存短时保留。下载路径使用随机标识，不接受文件系统路径。
use axum::{body::Bytes, http::header};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};
use zenpie_plugins_kit::{b64_decode, mcp_error_result, str_of};

use crate::auth::nonce;

const LIFETIME: Duration = Duration::from_secs(30 * 60);
const MAX_TOTAL: usize = 64 * 1024 * 1024;
const MAX_CLIP: usize = 16 * 1024 * 1024;

struct Clip {
    path: String,
    expires: Instant,
    mime: &'static str,
    data: Bytes,
}

#[derive(Default)]
pub struct Downloads(VecDeque<Clip>);

impl Downloads {
    pub fn expire(&mut self) {
        let now = Instant::now();
        self.0.retain(|e| e.expires > now);
    }

    pub fn add(&mut self, item: &Value, port: u16) -> Value {
        let format = str_of(item, "format");
        let Some(data) = b64_decode(str_of(item, "data")) else {
            return mcp_error_result("录像数据无效");
        };
        if data.len() > MAX_CLIP {
            return mcp_error_result("录像超过 16 MiB，请缩短录制时长");
        }
        let mime = match format {
            "mp4" if data.get(4..8) == Some(b"ftyp") => "video/mp4",
            "gif" if data.starts_with(b"GIF89a") => "image/gif",
            _ => return mcp_error_result("录像格式无效"),
        };
        self.expire();
        let mut size = data.len() + self.0.iter().map(|c| c.data.len()).sum::<usize>();
        while size > MAX_TOTAL || self.0.len() >= 16 {
            if let Some(old) = self.0.pop_front() {
                size -= old.data.len();
            } else {
                break;
            }
        }
        let path = format!("{}.{}", nonce(), format);
        let url = format!("http://127.0.0.1:{port}/recordings/{path}");
        self.0.push_back(Clip {
            path,
            mime,
            expires: Instant::now() + LIFETIME,
            data: data.into(),
        });
        let frames = item["frames"].as_u64().unwrap_or(0);
        let warning = if item["full"] == true {
            "（已达到录制上限）"
        } else {
            ""
        };
        let text = format!(
            "已录制 {frames} 帧{warning}。[下载 {format} 录像]({url})，仅本机可访问，最多保留 30 分钟。"
        );
        json!({"content":[{"type":"text","text":text}],"isError":false})
    }

    pub fn get(&mut self, path: &str) -> Option<([(header::HeaderName, &'static str); 4], Bytes)> {
        self.expire();
        let clip = self.0.iter().find(|e| e.path == path)?;
        Some((
            [
                (header::CONTENT_TYPE, clip.mime),
                (header::CONTENT_DISPOSITION, "attachment"),
                (header::CACHE_CONTROL, "no-store"),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            ],
            clip.data.clone(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_and_expires_recordings_without_accepting_paths() {
        let mut clips = Downloads::default();
        let gif = json!({"format":"gif","data":"R0lGODlh","frames":1});
        let ok = clips.add(&gif, 3697);
        assert_eq!(ok["isError"], false);
        let path = clips.0[0].path.clone();
        assert!(ok["content"][0]["text"].as_str().unwrap().contains(&path));
        assert_eq!(clips.get(&path).unwrap().1.as_ref(), b"GIF89a");
        assert!(clips.get("../pairing-key").is_none());
        for _ in 0..16 {
            clips.add(&gif, 3697);
        }
        assert_eq!(clips.0.len(), 16);
        assert!(clips.get(&path).is_none());
        let path = clips.0[0].path.clone();
        clips.0[0].expires = Instant::now();
        assert!(clips.get(&path).is_none());
        assert_eq!(clips.0.len(), 15);
        for bad in [
            json!({"format":"mp4","data":"R0lGODlh"}),
            json!({"format":"gif","data":"@@"}),
        ] {
            assert_eq!(clips.add(&bad, 3697)["isError"], true);
        }
        assert_eq!(clips.0.len(), 15);
    }
}
