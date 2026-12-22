use std::collections::{HashMap, VecDeque};
use std::io::Cursor;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use bytes::Bytes;
use gif::{Encoder as GifEncoder, Frame as GifFrame, Repeat};
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::{ColorType, DynamicImage, Rgba, RgbaImage};
use mp4::{AvcConfig, MediaConfig, Mp4Config, Mp4Sample, Mp4Writer, TrackConfig, TrackType};
use rusty_h264_common::YuvFrame;
use rusty_h264_encoder::{Encoder as H264Encoder, EncoderConfig, Preset};
use serde::Deserialize;
use serde_json::Value;

use crate::font5x7::draw_caption_strip;

const INLINE_SHOT_MAX_WIDTH: u32 = 1024;
const RECORD_WIDTH: u32 = 800;
const RECORD_MAX_CONTENT_HEIGHT: u32 = 2400;
const RECORD_STRIP_HEIGHT: u32 = 24;
const RECORD_MAX_FRAMES: usize = 300;
const RECORD_MAX_SESSIONS: usize = 8;
const RECORD_MAX_TOTAL_BYTES: usize = 256 * 1024 * 1024;
const RECORD_IDLE_TTL: Duration = Duration::from_secs(30 * 60);
const MEDIA_TTL_SECS: u64 = 3600;
const MEDIA_MAX_BYTES: usize = 256 * 1024 * 1024;

pub fn decode_screenshot_image(b64_data: &str) -> Result<DynamicImage, String> {
    let raw = base64::engine::general_purpose::STANDARD
        .decode(b64_data.trim())
        .map_err(|e| format!("base64 decode failed: {e}"))?;
    image::load_from_memory(&raw).map_err(|e| format!("image decode failed: {e}"))
}

pub fn downscale_decoded_jpeg(img: &DynamicImage) -> Option<String> {
    if img.width() == 0 || img.height() == 0 {
        return None;
    }
    let rgb = if img.width() > INLINE_SHOT_MAX_WIDTH {
        let new_h = (img.height().saturating_mul(INLINE_SHOT_MAX_WIDTH) / img.width()).max(1);
        img.resize_exact(INLINE_SHOT_MAX_WIDTH, new_h, FilterType::Triangle)
            .to_rgb8()
    } else {
        img.to_rgb8()
    };
    let mut out = Vec::new();
    let mut enc = JpegEncoder::new_with_quality(&mut out, 75);
    enc.encode(
        rgb.as_raw(),
        rgb.width(),
        rgb.height(),
        ColorType::Rgb8.into(),
    )
    .ok()?;
    Some(base64::engine::general_purpose::STANDARD.encode(out))
}

pub fn is_recording_worthy(tool: &str, tabs_action: &str) -> bool {
    if tool == "browser_tabs" {
        return matches!(tabs_action, "new" | "select");
    }
    !matches!(
        tool,
        "browser_snapshot" | "browser_text" | "browser_console" | "browser_screenshot"
    )
}

pub fn recording_caption(step: usize, action: &str, args: &Value) -> String {
    let mut caption = format!("{step}  {action}");
    for key in ["url", "ref", "key", "direction", "from"] {
        if let Some(val) = args
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            let clean: String = val
                .chars()
                .map(|c| {
                    if c.is_ascii_graphic() || c == ' ' {
                        c
                    } else {
                        '?'
                    }
                })
                .collect();
            let clipped = if clean.len() > 76 {
                format!("{}...", &clean[..73])
            } else {
                clean
            };
            caption.push_str("  ");
            caption.push_str(&clipped);
            if key == "from"
                && let Some(to) = args
                    .get("to")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
            {
                caption.push_str(" -> ");
                caption.push_str(to);
            }
            break;
        }
    }
    caption
}

pub fn render_recording_frame_from_image(
    src: &DynamicImage,
    caption: &str,
) -> Result<RgbaImage, String> {
    if src.width() == 0 || src.height() == 0 {
        return Err("empty screenshot dimensions".to_string());
    }
    let content_h = (src.height().saturating_mul(RECORD_WIDTH) / src.width())
        .clamp(16, RECORD_MAX_CONTENT_HEIGHT);
    let mut total_h = content_h.saturating_add(RECORD_STRIP_HEIGHT);
    if total_h % 2 == 1 {
        total_h = total_h.saturating_add(1);
    }
    let scaled = src
        .resize_exact(RECORD_WIDTH, content_h, FilterType::Triangle)
        .to_rgba8();
    let mut canvas = RgbaImage::from_pixel(RECORD_WIDTH, total_h, Rgba([0x1f, 0x24, 0x2d, 0xff]));
    image::imageops::replace(&mut canvas, &scaled, 0, 0);
    draw_caption_strip(&mut canvas, content_h, caption);
    Ok(canvas)
}

pub struct CompletedRecording {
    pub frames: Vec<RgbaImage>,
    pub truncated: bool,
    pub elapsed: Duration,
}

struct ActiveRecording {
    generation: u64,
    frames: Vec<RgbaImage>,
    bytes: usize,
    next_step: usize,
    truncated: bool,
    started: Instant,
    last_touched: Instant,
}

#[derive(Default)]
struct RecordingBookInner {
    sessions: HashMap<String, ActiveRecording>,
    total_bytes: usize,
    next_gen: u64,
}

#[derive(Default)]
pub struct RecordingBook {
    inner: Mutex<RecordingBookInner>,
}

impl RecordingBook {
    fn evict_expired(inner: &mut RecordingBookInner, now: Instant) {
        let mut freed = 0usize;
        inner.sessions.retain(|_, rec| {
            let keep = now.duration_since(rec.last_touched) <= RECORD_IDLE_TTL;
            if !keep {
                freed = freed.saturating_add(rec.bytes);
            }
            keep
        });
        inner.total_bytes = inner.total_bytes.saturating_sub(freed);
    }

    fn evict_oldest_other(inner: &mut RecordingBookInner, keep_session: &str) -> bool {
        let oldest = inner
            .sessions
            .iter()
            .filter(|(k, _)| k.as_str() != keep_session)
            .min_by_key(|(_, r)| r.last_touched)
            .map(|(k, _)| k.clone());
        let Some(victim) = oldest else {
            return false;
        };
        if let Some(removed) = inner.sessions.remove(&victim) {
            inner.total_bytes = inner.total_bytes.saturating_sub(removed.bytes);
        }
        true
    }

    pub fn start(&self, session: &str) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        Self::evict_expired(&mut guard, now);
        if let Some(prev) = guard.sessions.remove(session) {
            guard.total_bytes = guard.total_bytes.saturating_sub(prev.bytes);
        }
        while guard.sessions.len() >= RECORD_MAX_SESSIONS {
            if !Self::evict_oldest_other(&mut guard, session) {
                break;
            }
        }
        guard.next_gen = guard.next_gen.wrapping_add(1);
        let generation = guard.next_gen;
        guard.sessions.insert(
            session.to_string(),
            ActiveRecording {
                generation,
                frames: Vec::new(),
                bytes: 0,
                next_step: 0,
                truncated: false,
                started: now,
                last_touched: now,
            },
        );
    }

    pub fn reserve_step(&self, session: &str) -> Option<(u64, usize)> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        Self::evict_expired(&mut guard, now);
        let rec = guard.sessions.get_mut(session)?;
        rec.last_touched = now;
        if rec.truncated || rec.next_step >= RECORD_MAX_FRAMES {
            rec.truncated = true;
            return None;
        }
        rec.next_step += 1;
        Some((rec.generation, rec.next_step))
    }

    pub fn push_frame(&self, session: &str, generation: u64, frame: RgbaImage) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        Self::evict_expired(&mut guard, now);
        let frame_bytes = frame.as_raw().len();
        let valid = guard
            .sessions
            .get(session)
            .is_some_and(|r| r.generation == generation);
        if !valid {
            return;
        }
        while guard.total_bytes.saturating_add(frame_bytes) > RECORD_MAX_TOTAL_BYTES {
            if !Self::evict_oldest_other(&mut guard, session) {
                break;
            }
        }
        let can_fit = guard.total_bytes.saturating_add(frame_bytes) <= RECORD_MAX_TOTAL_BYTES;
        let Some(rec) = guard.sessions.get_mut(session) else {
            return;
        };
        rec.last_touched = now;
        if rec.truncated || rec.frames.len() >= RECORD_MAX_FRAMES || !can_fit {
            rec.truncated = true;
            return;
        }
        rec.bytes = rec.bytes.saturating_add(frame_bytes);
        rec.frames.push(frame);
        guard.total_bytes = guard.total_bytes.saturating_add(frame_bytes);
    }

    pub fn stop(&self, session: &str) -> Option<CompletedRecording> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        Self::evict_expired(&mut guard, now);
        let rec = guard.sessions.remove(session)?;
        guard.total_bytes = guard.total_bytes.saturating_sub(rec.bytes);
        Some(CompletedRecording {
            frames: rec.frames,
            truncated: rec.truncated,
            elapsed: rec.started.elapsed(),
        })
    }

    pub fn max_frames() -> usize {
        RECORD_MAX_FRAMES
    }
}

pub fn encode_mp4(frames: &[RgbaImage]) -> Result<Vec<u8>, String> {
    let first = frames
        .first()
        .ok_or_else(|| "no frames to encode".to_string())?;
    let width = ((first.width().max(16) + 1) & !1) as usize;
    let height = ((first.height().max(16) + 1) & !1) as usize;
    let width_u16 = u16::try_from(width).map_err(|_| "frame width exceeds MP4 u16 limit")?;
    let height_u16 = u16::try_from(height).map_err(|_| "frame height exceeds MP4 u16 limit")?;

    let mut cfg = EncoderConfig::new(width, height);
    cfg.qp = 23;
    cfg.preset = Preset::Fast;
    cfg.lookahead = 0;
    cfg.mbtree = false;
    cfg.scenecut = 0;

    let mut encoder = H264Encoder::new(cfg).map_err(|e| format!("H.264 init failed: {e:?}"))?;
    let mut sps: Option<Vec<u8>> = None;
    let mut pps: Option<Vec<u8>> = None;
    let mut encoded_samples: Vec<(Vec<u8>, bool, u32)> = Vec::with_capacity(frames.len());

    for (idx, img) in frames.iter().enumerate() {
        let yuv = if img.width() as usize == width && img.height() as usize == height {
            rgba_to_yuv420(img)
        } else {
            rgba_to_yuv420(&normalize_frame_size(img, width as u32, height as u32))
        };
        let mut annex_b = encoder.encode(&yuv);
        if idx + 1 == frames.len() {
            annex_b.extend_from_slice(&encoder.flush());
        }
        let mut avcc = Vec::new();
        let mut is_sync = false;
        for nalu in split_annex_b_nalus(&annex_b) {
            if nalu.is_empty() {
                continue;
            }
            let nal_type = nalu[0] & 0x1f;
            match nal_type {
                7 => {
                    if sps.is_none() {
                        sps = Some(nalu.to_vec());
                    }
                }
                8 => {
                    if pps.is_none() {
                        pps = Some(nalu.to_vec());
                    }
                }
                9 => {}
                _ => {
                    if nal_type == 5 {
                        is_sync = true;
                    }
                    let len = u32::try_from(nalu.len()).map_err(|_| "NALU too large")?;
                    avcc.extend_from_slice(&len.to_be_bytes());
                    avcc.extend_from_slice(nalu);
                }
            }
        }
        if !avcc.is_empty() {
            let duration_ms = if idx + 1 == frames.len() { 3000 } else { 1000 };
            encoded_samples.push((avcc, is_sync, duration_ms));
        }
    }

    let seq_param_set = sps.ok_or_else(|| "H.264 stream produced no SPS".to_string())?;
    let pic_param_set = pps.ok_or_else(|| "H.264 stream produced no PPS".to_string())?;
    if encoded_samples.is_empty() {
        return Err("H.264 stream produced no video samples".to_string());
    }

    let mp4_cfg = Mp4Config {
        major_brand: "isom".parse().map_err(|e| format!("mp4 brand: {e}"))?,
        minor_version: 512,
        compatible_brands: vec![
            "isom".parse().map_err(|e| format!("mp4 brand: {e}"))?,
            "iso2".parse().map_err(|e| format!("mp4 brand: {e}"))?,
            "avc1".parse().map_err(|e| format!("mp4 brand: {e}"))?,
            "mp41".parse().map_err(|e| format!("mp4 brand: {e}"))?,
        ],
        timescale: 1000,
    };

    let mut writer = Mp4Writer::write_start(Cursor::new(Vec::new()), &mp4_cfg)
        .map_err(|e| format!("mp4 header failed: {e}"))?;
    let track_cfg = TrackConfig {
        track_type: TrackType::Video,
        timescale: 1000,
        language: "und".to_string(),
        media_conf: MediaConfig::AvcConfig(AvcConfig {
            width: width_u16,
            height: height_u16,
            seq_param_set,
            pic_param_set,
        }),
    };
    writer
        .add_track(&track_cfg)
        .map_err(|e| format!("mp4 add_track failed: {e}"))?;

    let mut start_time = 0u64;
    for (sample_bytes, is_sync, duration) in encoded_samples {
        let sample = Mp4Sample {
            start_time,
            duration,
            rendering_offset: 0,
            is_sync,
            bytes: Bytes::from(sample_bytes),
        };
        writer
            .write_sample(1, &sample)
            .map_err(|e| format!("mp4 write_sample failed: {e}"))?;
        start_time += u64::from(duration);
    }
    writer
        .write_end()
        .map_err(|e| format!("mp4 finalize failed: {e}"))?;
    Ok(writer.into_writer().into_inner())
}

pub fn encode_gif(frames: &[RgbaImage]) -> Result<Vec<u8>, String> {
    let first = frames
        .first()
        .ok_or_else(|| "no frames to encode".to_string())?;
    let width_u32 = first.width();
    let height_u32 = first.height();
    let width = u16::try_from(width_u32).map_err(|_| "frame width exceeds GIF u16 limit")?;
    let height = u16::try_from(height_u32).map_err(|_| "frame height exceeds GIF u16 limit")?;

    let mut out = Vec::new();
    {
        let mut enc = GifEncoder::new(&mut out, width, height, &[])
            .map_err(|e| format!("gif header failed: {e}"))?;
        enc.set_repeat(Repeat::Infinite)
            .map_err(|e| format!("gif repeat failed: {e}"))?;
        for (idx, img) in frames.iter().enumerate() {
            let normalized = normalize_frame_size(img, width_u32, height_u32);
            let mut rgba_bytes = normalized.into_raw();
            let mut gif_frame = GifFrame::from_rgba_speed(width, height, &mut rgba_bytes, 10);
            gif_frame.delay = if idx + 1 == frames.len() { 300 } else { 100 };
            enc.write_frame(&gif_frame)
                .map_err(|e| format!("gif write_frame failed: {e}"))?;
        }
    }
    Ok(out)
}

fn normalize_frame_size(img: &RgbaImage, width: u32, height: u32) -> RgbaImage {
    if img.width() == width && img.height() == height {
        img.clone()
    } else {
        DynamicImage::ImageRgba8(img.clone())
            .resize_exact(width, height, FilterType::Triangle)
            .to_rgba8()
    }
}

fn rgba_to_yuv420(img: &RgbaImage) -> YuvFrame {
    let w = img.width() as usize;
    let h = img.height() as usize;
    let mut frame = YuvFrame::black(w, h);
    let raw = img.as_raw();
    for y in 0..h {
        for x in 0..w {
            let off = (y * w + x) * 4;
            let r = i32::from(raw[off]);
            let g = i32::from(raw[off + 1]);
            let b = i32::from(raw[off + 2]);
            let luma = ((66 * r + 129 * g + 25 * b + 128) >> 8) + 16;
            frame.y[y * w + x] = luma.clamp(16, 235) as u8;
        }
    }
    let cw = w / 2;
    let ch = h / 2;
    for cy in 0..ch {
        for cx in 0..cw {
            let mut r_sum = 0i32;
            let mut g_sum = 0i32;
            let mut b_sum = 0i32;
            for dy in 0..2 {
                for dx in 0..2 {
                    let off = ((cy * 2 + dy) * w + (cx * 2 + dx)) * 4;
                    r_sum += i32::from(raw[off]);
                    g_sum += i32::from(raw[off + 1]);
                    b_sum += i32::from(raw[off + 2]);
                }
            }
            let r = (r_sum + 2) >> 2;
            let g = (g_sum + 2) >> 2;
            let b = (b_sum + 2) >> 2;
            let u = ((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128;
            let v = ((112 * r - 94 * g - 18 * b + 128) >> 8) + 128;
            frame.u[cy * cw + cx] = u.clamp(16, 240) as u8;
            frame.v[cy * cw + cx] = v.clamp(16, 240) as u8;
        }
    }
    frame
}

fn split_annex_b_nalus(stream: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0usize;
    while i + 3 <= stream.len() {
        if i + 4 <= stream.len() && stream[i..i + 4] == [0, 0, 0, 1] {
            starts.push((i, i + 4));
            i += 4;
        } else if stream[i..i + 3] == [0, 0, 1] {
            starts.push((i, i + 3));
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut nalus = Vec::with_capacity(starts.len());
    for (idx, &(_, payload_start)) in starts.iter().enumerate() {
        let payload_end = starts.get(idx + 1).map_or(stream.len(), |&(s, _)| s);
        if payload_start < payload_end {
            nalus.push(&stream[payload_start..payload_end]);
        }
    }
    nalus
}

struct StoredMedia {
    bytes: Bytes,
    mime_type: &'static str,
    expires_unix: u64,
}

struct MediaInner {
    items: HashMap<String, StoredMedia>,
    order: VecDeque<String>,
    total_bytes: usize,
}

pub struct MediaStore {
    secret: [u8; 32],
    inner: Mutex<MediaInner>,
}

impl Default for MediaStore {
    fn default() -> Self {
        Self::new()
    }
}

impl MediaStore {
    pub fn new() -> Self {
        let mut secret = [0u8; 32];
        if zenpie_x::crypto::random_bytes(&mut secret).is_err() {
            secret = zenpie_x::crypto::sha256(zenpie_x::unique_stamp().as_bytes());
        }
        Self {
            secret,
            inner: Mutex::new(MediaInner {
                items: HashMap::new(),
                order: VecDeque::new(),
                total_bytes: 0,
            }),
        }
    }

    pub fn put(&self, data: Vec<u8>, mime_type: &'static str) -> String {
        let now = zenpie_x::now_unix_secs();
        let exp = now + MEDIA_TTL_SECS;
        let mut id_rand = [0u8; 16];
        let id = if zenpie_x::crypto::random_bytes(&mut id_rand).is_ok() {
            zenpie_x::crypto::hex_lower(&id_rand)
        } else {
            zenpie_x::crypto::sha256_hex(zenpie_x::unique_stamp().as_bytes())[..32].to_string()
        };
        let ext = if mime_type == "image/gif" {
            ".gif"
        } else {
            ".mp4"
        };
        let file_id = format!("{id}{ext}");

        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Self::evict_expired(&mut guard, now);
        while guard.total_bytes.saturating_add(data.len()) > MEDIA_MAX_BYTES {
            let Some(oldest) = guard.order.pop_front() else {
                break;
            };
            if let Some(removed) = guard.items.remove(&oldest) {
                guard.total_bytes = guard.total_bytes.saturating_sub(removed.bytes.len());
            }
        }
        guard.total_bytes = guard.total_bytes.saturating_add(data.len());
        guard.order.push_back(file_id.clone());
        guard.items.insert(
            file_id.clone(),
            StoredMedia {
                bytes: Bytes::from(data),
                mime_type,
                expires_unix: exp,
            },
        );
        drop(guard);

        let sig = self.sign(&file_id, exp);
        format!("/v1/media/{file_id}?t={exp}.{sig}")
    }

    fn sign(&self, file_id: &str, exp: u64) -> String {
        let payload = format!("{file_id}:{exp}");
        let mac = zenpie_x::crypto::hmac_sha256(&self.secret, payload.as_bytes());
        zenpie_x::crypto::hex_lower(&mac)
    }

    pub fn get_verified(&self, file_id: &str, token: &str) -> Option<(Bytes, &'static str)> {
        let (exp_str, sig_hex) = token.split_once('.')?;
        let exp: u64 = exp_str.parse().ok()?;
        let now = zenpie_x::now_unix_secs();
        if now > exp {
            return None;
        }
        let expected = self.sign(file_id, exp);
        if !zenpie_x::crypto::constant_time_eq(sig_hex.as_bytes(), expected.as_bytes()) {
            return None;
        }
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Self::evict_expired(&mut guard, now);
        let item = guard.items.get(file_id)?;
        Some((item.bytes.clone(), item.mime_type))
    }

    fn evict_expired(inner: &mut MediaInner, now: u64) {
        while let Some(front) = inner.order.front() {
            let expired = inner.items.get(front).is_none_or(|m| now > m.expires_unix);
            if !expired {
                break;
            }
            let key = inner.order.pop_front().unwrap_or_default();
            if let Some(removed) = inner.items.remove(&key) {
                inner.total_bytes = inner.total_bytes.saturating_sub(removed.bytes.len());
            }
        }
    }
}

#[derive(Deserialize)]
pub struct MediaQuery {
    pub t: Option<String>,
}

pub async fn media_download_handler(
    State(store): State<std::sync::Arc<MediaStore>>,
    AxumPath(id): AxumPath<String>,
    Query(query): Query<MediaQuery>,
    headers: HeaderMap,
) -> Response {
    let Some(token) = query.t.as_deref() else {
        return (StatusCode::FORBIDDEN, "missing signature token").into_response();
    };
    let Some((bytes, mime)) = store.get_verified(&id, token) else {
        return (
            StatusCode::NOT_FOUND,
            "recording expired or invalid signature",
        )
            .into_response();
    };
    let total = bytes.len();
    if let Some(range_hdr) = headers.get(header::RANGE).and_then(|v| v.to_str().ok())
        && let Some((start, end)) = parse_byte_range(range_hdr, total)
    {
        let slice = bytes.slice(start..=end);
        let content_range = format!("bytes {start}-{end}/{total}");
        return (
            StatusCode::PARTIAL_CONTENT,
            [
                (header::CONTENT_TYPE, mime.to_string()),
                (header::ACCEPT_RANGES, "bytes".to_string()),
                (header::CONTENT_RANGE, content_range),
                (header::CONTENT_LENGTH, slice.len().to_string()),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_string()),
            ],
            slice,
        )
            .into_response();
    }

    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, mime.to_string()),
            (header::ACCEPT_RANGES, "bytes".to_string()),
            (header::CONTENT_LENGTH, total.to_string()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_string()),
        ],
        bytes,
    )
        .into_response()
}

fn parse_byte_range(raw: &str, total: usize) -> Option<(usize, usize)> {
    if total == 0 {
        return None;
    }
    let spec = raw.strip_prefix("bytes=")?.split(',').next()?.trim();
    let (start_s, end_s) = spec.split_once('-')?;
    if start_s.is_empty() {
        let suffix: usize = end_s.parse().ok()?;
        if suffix == 0 {
            return None;
        }
        let start = total.saturating_sub(suffix);
        Some((start, total - 1))
    } else {
        let start: usize = start_s.parse().ok()?;
        if start >= total {
            return None;
        }
        let end = if end_s.is_empty() {
            total - 1
        } else {
            end_s.parse::<usize>().ok()?.min(total - 1)
        };
        (start <= end).then_some((start, end))
    }
}
