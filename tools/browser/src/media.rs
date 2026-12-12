//! 纯 Rust 截图缩放、录屏动作条绘制、GIF 动图编码与零汇编 H.264 MP4 编码。

use std::io::Cursor;

use gif::{Encoder as GifEncoder, Frame as GifFrame, Repeat};
use image::codecs::jpeg::JpegEncoder;
use image::imageops::{FilterType, resize};
use image::{DynamicImage, ImageReader, Limits, Rgb, RgbImage};
use mp4::{
    AvcConfig, Bytes, FourCC, MediaConfig, Mp4Config, Mp4Sample, Mp4Writer, TrackConfig, TrackType,
};
use rusty_h264_common::YuvFrame;
use rusty_h264_encoder::{Encoder as H264Encoder, EncoderConfig};
use serde_json::Value;
use zenpie_plugins_kit::b64_decode;

use crate::font5x7::glyph_5x7;

/// 单张原始截图允许解码的最大输入字节数（12 MiB）。
pub const MAX_RAW_IMAGE_BYTES: usize = 12 * 1024 * 1024;
/// 单张解码后图像允许的最大宽高（防解压炸弹）。
pub const MAX_DECODED_DIMENSION: u32 = 8192;
/// 单张解码图像允许的最大内存分配（64 MiB）。
pub const MAX_DECODE_ALLOC_BYTES: u64 = 64 * 1024 * 1024;
/// 截图默认最长边上限（像素）。
pub const DEFAULT_SCREENSHOT_MAX_SIDE: u32 = 1024;
/// 截图默认 JPEG 质量。
pub const DEFAULT_SCREENSHOT_QUALITY: u8 = 75;
/// 录屏帧默认最长边上限（像素）。
pub const DEFAULT_RECORDING_MAX_SIDE: u32 = 800;
/// 录屏默认最大帧数。
pub const DEFAULT_RECORDING_MAX_FRAMES: u32 = 60;
/// 录屏硬性最大帧数上限。
pub const HARD_MAX_RECORDING_FRAMES: u32 = 120;
/// 录屏默认帧缓存总字节上限（8 MiB）。
pub const DEFAULT_RECORDING_MAX_BYTES: u64 = 8 * 1024 * 1024;
/// 录屏硬性帧缓存总字节上限（10 MiB，低于宿主 16 MiB 易失存储上限）。
pub const HARD_MAX_RECORDING_BYTES: u64 = 10 * 1024 * 1024;
/// 单帧录屏 JPEG 允许写入易失存储的最大字节数（512 KiB，低于宿主单键 1 MiB 上限）。
pub const MAX_SINGLE_FRAME_BYTES: usize = 512 * 1024;
/// GIF / MP4 编码后原始字节硬上限（10 MiB；Base64 展开约 13.3 MiB，严格低于 16 MiB Wasm 控制面消息上限）。
pub const HARD_MAX_ENCODED_MEDIA_BYTES: usize = 10 * 1024 * 1024;

/// 校验编码后媒体体积是否超过硬上限，超限时返回可操作的错误提示（避免触发宿主 16 MiB 控制消息陷阱）。
pub fn check_encoded_media_size(
    bytes: &[u8],
    max_bytes: usize,
    format_label: &str,
) -> Result<(), String> {
    if bytes.len() > max_bytes {
        return Err(format!(
            "{format_label} 编码产物大小 {} 字节超过上限 {} 字节，请降低录屏帧数（recording_max_frames）或缩小画面尺寸（recording_max_side），或改用体积更小的 MP4 格式。",
            bytes.len(),
            max_bytes
        ));
    }
    Ok(())
}
/// 录屏帧底部动作条高度（像素，保持偶数以对齐 YUV420）。
pub const ACTION_BAR_HEIGHT: u32 = 24;
/// H.264 编码固定量化参数（清晰呈现界面文字同时保持高压缩比）。
const H264_QP: u8 = 26;

/// 从插件设置解析出的截图与录屏策略参数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaSettings {
    pub screenshot_max_side: u32,
    pub screenshot_quality: u8,
    pub recording_max_side: u32,
    pub recording_max_frames: u32,
    pub recording_max_bytes: u64,
    pub default_format: String,
}

impl Default for MediaSettings {
    fn default() -> Self {
        Self {
            screenshot_max_side: DEFAULT_SCREENSHOT_MAX_SIDE,
            screenshot_quality: DEFAULT_SCREENSHOT_QUALITY,
            recording_max_side: DEFAULT_RECORDING_MAX_SIDE,
            recording_max_frames: DEFAULT_RECORDING_MAX_FRAMES,
            recording_max_bytes: DEFAULT_RECORDING_MAX_BYTES,
            default_format: "mp4".into(),
        }
    }
}

impl MediaSettings {
    /// 从模块设置 JSON 读取并钳制到安全上限。
    pub fn from_settings(settings: &Value) -> Self {
        let mut out = Self::default();
        if let Some(n) = settings.get("screenshot_max_side").and_then(Value::as_u64) {
            out.screenshot_max_side = (n as u32).clamp(256, 2048);
        }
        if let Some(n) = settings.get("screenshot_quality").and_then(Value::as_u64) {
            out.screenshot_quality = (n as u8).clamp(40, 95);
        }
        if let Some(n) = settings.get("recording_max_side").and_then(Value::as_u64) {
            out.recording_max_side = (n as u32).clamp(320, 1280);
        }
        if let Some(n) = settings.get("recording_max_frames").and_then(Value::as_u64) {
            out.recording_max_frames = (n as u32).clamp(5, HARD_MAX_RECORDING_FRAMES);
        }
        if let Some(mb) = settings.get("recording_max_mb").and_then(Value::as_u64) {
            let bytes = mb.saturating_mul(1024 * 1024);
            out.recording_max_bytes = bytes.clamp(1024 * 1024, HARD_MAX_RECORDING_BYTES);
        }
        if let Some(fmt) = settings
            .get("recording_default_format")
            .and_then(Value::as_str)
        {
            let lower = fmt.trim().to_ascii_lowercase();
            if matches!(lower.as_str(), "mp4" | "gif") {
                out.default_format = lower;
            }
        }
        out
    }
}

/// 处理完成后的 JPEG 截图结果。
#[derive(Debug, Clone)]
pub struct ProcessedImage {
    pub jpeg_bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

fn strip_data_url_prefix(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("data:")
        && let Some((_, body)) = rest.split_once(",")
    {
        return body.trim();
    }
    trimmed
}

fn decode_base64_image(raw_b64: &str) -> Result<DynamicImage, String> {
    let body = strip_data_url_prefix(raw_b64);
    let bytes = b64_decode(body).ok_or_else(|| "图像 Base64 解码失败".to_string())?;
    decode_image_bounded(&bytes)
}

fn decode_image_bounded(bytes: &[u8]) -> Result<DynamicImage, String> {
    if bytes.is_empty() {
        return Err("图像数据为空".into());
    }
    if bytes.len() > MAX_RAW_IMAGE_BYTES {
        return Err(format!(
            "输入图像超过上限（{} > {} 字节）",
            bytes.len(),
            MAX_RAW_IMAGE_BYTES
        ));
    }
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| format!("无法识别图像格式：{e}"))?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_DECODED_DIMENSION);
    limits.max_image_height = Some(MAX_DECODED_DIMENSION);
    limits.max_alloc = Some(MAX_DECODE_ALLOC_BYTES);
    reader.limits(limits);
    reader.decode().map_err(|e| format!("图像解码失败：{e}"))
}

fn scaled_dimensions(w: u32, h: u32, max_side: u32) -> (u32, u32) {
    let longest = w.max(h);
    if longest <= max_side || longest == 0 {
        return (w.max(1), h.max(1));
    }
    let new_w = ((u64::from(w) * u64::from(max_side)) / u64::from(longest)).max(1) as u32;
    let new_h = ((u64::from(h) * u64::from(max_side)) / u64::from(longest)).max(1) as u32;
    (new_w, new_h)
}

fn encode_rgb_jpeg(img: &RgbImage, quality: u8) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity((img.width() as usize * img.height() as usize) / 8 + 1024);
    let mut enc = JpegEncoder::new_with_quality(&mut out, quality);
    enc.encode_image(img)
        .map_err(|e| format!("JPEG 编码失败：{e}"))?;
    Ok(out)
}

/// 将原始截图缩放至最长边不超过 `max_side`（不放大）并编码为 JPEG。
pub fn process_screenshot(
    raw_b64: &str,
    max_side: u32,
    quality: u8,
) -> Result<ProcessedImage, String> {
    let img = decode_base64_image(raw_b64)?;
    let rgb = img.to_rgb8();
    let (w, h) = rgb.dimensions();
    let (tw, th) = scaled_dimensions(w, h, max_side.clamp(16, 4096));
    let final_rgb = if tw != w || th != h {
        resize(&rgb, tw, th, FilterType::Triangle)
    } else {
        rgb
    };
    let jpeg_bytes = encode_rgb_jpeg(&final_rgb, quality.clamp(40, 95))?;
    Ok(ProcessedImage {
        jpeg_bytes,
        width: tw,
        height: th,
    })
}

fn make_even_at_least_16(n: u32) -> u32 {
    let clamped = n.max(16);
    clamped & !1
}

fn draw_action_bar(canvas: &mut RgbImage, start_y: u32, label: &str) {
    let (width, height) = canvas.dimensions();
    let border = Rgb([64, 64, 76]);
    let bg = Rgb([30, 30, 36]);
    let fg = Rgb([244, 244, 245]);

    for y in start_y..height {
        let color = if y == start_y { border } else { bg };
        for x in 0..width {
            canvas.put_pixel(x, y, color);
        }
    }

    let text_y = start_y + 9;
    let mut cursor_x = 8u32;
    for b in label.bytes() {
        if cursor_x + 6 >= width {
            break;
        }
        let glyph = glyph_5x7(b);
        for (row_idx, row_mask) in glyph.iter().enumerate() {
            let py = text_y + row_idx as u32;
            if py >= height {
                break;
            }
            for col in 0..5u32 {
                if (row_mask & (1 << (4 - col))) != 0 {
                    canvas.put_pixel(cursor_x + col, py, fg);
                }
            }
        }
        cursor_x += 6;
    }
}

/// 生成单帧录屏图像：最长边不超过 `max_side`、宽高均为偶数（≥16），底部拼接动作条并编码为有界 JPEG。
pub fn render_recording_frame(
    raw_b64: &str,
    label: &str,
    max_side: u32,
) -> Result<Vec<u8>, String> {
    let img = decode_base64_image(raw_b64)?;
    let rgb = img.to_rgb8();
    let (w, h) = rgb.dimensions();
    let cap = max_side.clamp(64, 1280);
    let (mut tw, mut th) = scaled_dimensions(w, h, cap);
    tw = make_even_at_least_16(tw);
    th = make_even_at_least_16(th);
    if th + ACTION_BAR_HEIGHT > cap && cap > ACTION_BAR_HEIGHT + 16 {
        let max_body_h = make_even_at_least_16(cap - ACTION_BAR_HEIGHT);
        if th > max_body_h {
            tw = make_even_at_least_16(
                ((u64::from(tw) * u64::from(max_body_h)) / u64::from(th)) as u32,
            );
            th = max_body_h;
        }
    }

    let scaled = if tw != w || th != h {
        resize(&rgb, tw, th, FilterType::Triangle)
    } else {
        rgb
    };
    let total_h = th + ACTION_BAR_HEIGHT;
    let mut canvas = RgbImage::new(tw, total_h);
    for y in 0..th {
        for x in 0..tw {
            canvas.put_pixel(x, y, *scaled.get_pixel(x, y));
        }
    }
    draw_action_bar(&mut canvas, th, label);

    let mut jpeg = encode_rgb_jpeg(&canvas, 78)?;
    if jpeg.len() > MAX_SINGLE_FRAME_BYTES {
        jpeg = encode_rgb_jpeg(&canvas, 58)?;
    }
    if jpeg.len() > MAX_SINGLE_FRAME_BYTES {
        return Err(format!(
            "单帧录屏体积超限（{} > {} 字节）",
            jpeg.len(),
            MAX_SINGLE_FRAME_BYTES
        ));
    }
    Ok(jpeg)
}

fn decode_recording_frames(jpeg_frames: &[Vec<u8>]) -> Result<Vec<RgbImage>, String> {
    if jpeg_frames.is_empty() {
        return Err("录屏帧列表为空".into());
    }
    if jpeg_frames.len() > HARD_MAX_RECORDING_FRAMES as usize {
        return Err(format!(
            "录屏帧数超过硬上限（{} > {HARD_MAX_RECORDING_FRAMES}）",
            jpeg_frames.len()
        ));
    }
    let mut out = Vec::with_capacity(jpeg_frames.len());
    let mut target_dims: Option<(u32, u32)> = None;
    for raw in jpeg_frames {
        let img = decode_image_bounded(raw)?.to_rgb8();
        let (w, h) = img.dimensions();
        let (tw, th) = match target_dims {
            Some(dims) => dims,
            None => {
                let dims = (make_even_at_least_16(w), make_even_at_least_16(h));
                target_dims = Some(dims);
                dims
            }
        };
        let normalized = if w != tw || h != th {
            resize(&img, tw, th, FilterType::Triangle)
        } else {
            img
        };
        out.push(normalized);
    }
    Ok(out)
}

/// 将录屏帧序列编码为纯 Rust 动画 GIF（`GIF89a`，末帧停留 3 倍时长）。
pub fn encode_gif(jpeg_frames: &[Vec<u8>], frame_delay_cs: u16) -> Result<Vec<u8>, String> {
    let frames = decode_recording_frames(jpeg_frames)?;
    let (w, h) = frames[0].dimensions();
    let w16 = u16::try_from(w).map_err(|_| "GIF 宽度超出 u16 范围".to_string())?;
    let h16 = u16::try_from(h).map_err(|_| "GIF 高度超出 u16 范围".to_string())?;

    let mut out = Vec::new();
    {
        let mut enc = GifEncoder::new(&mut out, w16, h16, &[])
            .map_err(|e| format!("初始化 GIF 编码器失败：{e}"))?;
        enc.set_repeat(Repeat::Infinite)
            .map_err(|e| format!("设置 GIF 循环次数失败：{e}"))?;
        let last_idx = frames.len() - 1;
        for (idx, rgb) in frames.iter().enumerate() {
            let mut frame = GifFrame::from_rgb_speed(w16, h16, rgb.as_raw(), 20);
            frame.delay = if idx == last_idx {
                frame_delay_cs.saturating_mul(3)
            } else {
                frame_delay_cs
            };
            enc.write_frame(&frame)
                .map_err(|e| format!("写入 GIF 第 {} 帧失败：{e}", idx + 1))?;
        }
    }
    check_encoded_media_size(&out, HARD_MAX_ENCODED_MEDIA_BYTES, "GIF")?;
    Ok(out)
}

fn rgb_to_i420(rgb: &RgbImage) -> YuvFrame {
    let (w, h) = rgb.dimensions();
    let (wu, hu) = (w as usize, h as usize);
    let mut yuv = YuvFrame::black(wu, hu);
    let raw = rgb.as_raw();

    for y in 0..hu {
        for x in 0..wu {
            let off = (y * wu + x) * 3;
            let r = i32::from(raw[off]);
            let g = i32::from(raw[off + 1]);
            let b = i32::from(raw[off + 2]);
            let luma = ((66 * r + 129 * g + 25 * b + 128) >> 8) + 16;
            yuv.y[y * wu + x] = luma.clamp(16, 235) as u8;
        }
    }

    let cw = wu / 2;
    let ch = hu / 2;
    for cy in 0..ch {
        for cx in 0..cw {
            let mut r_sum = 0i32;
            let mut g_sum = 0i32;
            let mut b_sum = 0i32;
            for dy in 0..2 {
                for dx in 0..2 {
                    let off = ((cy * 2 + dy) * wu + (cx * 2 + dx)) * 3;
                    r_sum += i32::from(raw[off]);
                    g_sum += i32::from(raw[off + 1]);
                    b_sum += i32::from(raw[off + 2]);
                }
            }
            let r = r_sum / 4;
            let g = g_sum / 4;
            let b = b_sum / 4;
            let u = ((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128;
            let v = ((112 * r - 94 * g - 18 * b + 128) >> 8) + 128;
            yuv.u[cy * cw + cx] = u.clamp(16, 240) as u8;
            yuv.v[cy * cw + cx] = v.clamp(16, 240) as u8;
        }
    }
    yuv
}

fn split_annex_b_nals(bitstream: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0usize;
    while i + 3 <= bitstream.len() {
        if i + 4 <= bitstream.len()
            && bitstream[i] == 0
            && bitstream[i + 1] == 0
            && bitstream[i + 2] == 0
            && bitstream[i + 3] == 1
        {
            starts.push((i, i + 4));
            i += 4;
        } else if bitstream[i] == 0 && bitstream[i + 1] == 0 && bitstream[i + 2] == 1 {
            starts.push((i, i + 3));
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut nals = Vec::with_capacity(starts.len());
    for idx in 0..starts.len() {
        let (_, payload_start) = starts[idx];
        let payload_end = if idx + 1 < starts.len() {
            starts[idx + 1].0
        } else {
            bitstream.len()
        };
        if payload_start < payload_end {
            nals.push(&bitstream[payload_start..payload_end]);
        }
    }
    nals
}

/// 将录屏帧序列编码为纯 Rust 零汇编 H.264 MP4（`Constrained Baseline` + ISO BMFF `avc1`）。
pub fn encode_mp4(jpeg_frames: &[Vec<u8>], frame_duration_ms: u32) -> Result<Vec<u8>, String> {
    let frames = decode_recording_frames(jpeg_frames)?;
    let (w, h) = frames[0].dimensions();
    let w16 = u16::try_from(w).map_err(|_| "MP4 宽度超出 u16 范围".to_string())?;
    let h16 = u16::try_from(h).map_err(|_| "MP4 高度超出 u16 范围".to_string())?;

    let mut cfg = EncoderConfig::baseline(w as usize, h as usize);
    cfg.qp = H264_QP;
    cfg.gop_size = 30;
    cfg.framerate = 1.0;

    let mut h264 = H264Encoder::new(cfg).map_err(|e| format!("初始化 H.264 编码器失败：{e}"))?;

    let mut sps: Option<Vec<u8>> = None;
    let mut pps: Option<Vec<u8>> = None;
    let mut samples: Vec<(Vec<u8>, bool)> = Vec::with_capacity(frames.len());

    let mut ingest_au = |au: &[u8]| {
        if au.is_empty() {
            return;
        }
        let mut avcc_sample = Vec::new();
        let mut is_sync = false;
        for nal in split_annex_b_nals(au) {
            let nal_type = nal[0] & 0x1f;
            match nal_type {
                7 => {
                    if sps.is_none() {
                        sps = Some(nal.to_vec());
                    }
                }
                8 => {
                    if pps.is_none() {
                        pps = Some(nal.to_vec());
                    }
                }
                5 => {
                    is_sync = true;
                    avcc_sample.extend_from_slice(&(nal.len() as u32).to_be_bytes());
                    avcc_sample.extend_from_slice(nal);
                }
                1 => {
                    avcc_sample.extend_from_slice(&(nal.len() as u32).to_be_bytes());
                    avcc_sample.extend_from_slice(nal);
                }
                _ => {}
            }
        }
        if !avcc_sample.is_empty() {
            samples.push((avcc_sample, is_sync));
        }
    };

    for rgb in &frames {
        let yuv = rgb_to_i420(rgb);
        let au = h264.encode(&yuv);
        ingest_au(&au);
    }
    let tail = h264.flush();
    ingest_au(&tail);

    let sps_bytes = sps.ok_or_else(|| "H.264 码流缺少 SPS NAL".to_string())?;
    let pps_bytes = pps.ok_or_else(|| "H.264 码流缺少 PPS NAL".to_string())?;
    if samples.is_empty() {
        return Err("H.264 编码未产出任何视频帧".into());
    }

    let mp4_cfg = Mp4Config {
        major_brand: FourCC::from(*b"isom"),
        minor_version: 512,
        compatible_brands: vec![
            FourCC::from(*b"isom"),
            FourCC::from(*b"iso2"),
            FourCC::from(*b"avc1"),
            FourCC::from(*b"mp41"),
        ],
        timescale: 1000,
    };
    let cursor = Cursor::new(Vec::new());
    let mut writer = Mp4Writer::write_start(cursor, &mp4_cfg)
        .map_err(|e| format!("初始化 MP4 封装失败：{e}"))?;
    let track_cfg = TrackConfig {
        track_type: TrackType::Video,
        timescale: 1000,
        language: "und".into(),
        media_conf: MediaConfig::AvcConfig(AvcConfig {
            width: w16,
            height: h16,
            seq_param_set: sps_bytes,
            pic_param_set: pps_bytes,
        }),
    };
    writer
        .add_track(&track_cfg)
        .map_err(|e| format!("添加 MP4 视频轨道失败：{e}"))?;

    let last_idx = samples.len() - 1;
    let mut start_time = 0u64;
    for (idx, (bytes, is_sync)) in samples.into_iter().enumerate() {
        let dur = if idx == last_idx {
            frame_duration_ms.saturating_mul(3)
        } else {
            frame_duration_ms
        };
        let sample = Mp4Sample {
            start_time,
            duration: dur,
            rendering_offset: 0,
            is_sync,
            bytes: Bytes::from(bytes),
        };
        writer
            .write_sample(1, &sample)
            .map_err(|e| format!("写入 MP4 第 {} 帧失败：{e}", idx + 1))?;
        start_time = start_time.saturating_add(u64::from(dur));
    }
    writer
        .write_end()
        .map_err(|e| format!("封装 MP4 尾部失败：{e}"))?;
    let out = writer.into_writer().into_inner();
    check_encoded_media_size(&out, HARD_MAX_ENCODED_MEDIA_BYTES, "MP4")?;
    Ok(out)
}
