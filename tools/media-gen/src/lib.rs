//! `tools-media-gen`：ZenPie 生图与生视频工具插件（`tools` 多例槽位）。
//!
//! 导出 `generate_image`、`generate_video`、`generation_result` 三个标准 MCP 工具，
//! 通过 `bus-invoke("provider:<plugin_id>", "call", ...)` 复用已配置供应商的密钥池与路由，
//! 自身不保存密钥、不直连任何厂商域名，且采用 `<= 20s` 同步/异步混合轮询防止 MCP 客户端超时。

pub mod engine;
pub mod jobs;
pub mod multimodal;
pub mod telemetry;
#[cfg(test)]
mod tests;
pub mod ui;
#[cfg(target_arch = "wasm32")]
mod wasm;

use serde_json::{Value, json};
use zenpie_plugin::PluginError;
use zenpie_plugins_kit::net::validate_public_https_url;
use zenpie_plugins_kit::str_of;

pub use engine::{
    MediaIo, execute_generate_image, execute_generate_video, execute_generation_result,
    parse_video_job_id,
};
pub use jobs::mint_job_id;
pub use ui::describe_ui;

pub const GENERATE_IMAGE: &str = "generate_image";
pub const GENERATE_VIDEO: &str = "generate_video";
pub const GENERATION_RESULT: &str = "generation_result";
pub const TOOLS: [&str; 3] = [GENERATE_IMAGE, GENERATE_VIDEO, GENERATION_RESULT];

pub const WAIT_BUDGET_MS: u64 = 20_000;
pub const INITIAL_VIDEO_WAIT_BUDGET_MS: u64 = 15_000;
pub const POLL_INTERVAL_MS: u64 = 5_000;
pub const VIDEO_CREATE_TIMEOUT_MS: u32 = 15_000;
pub const POLL_HTTP_TIMEOUT_MS: u32 = 4_000;
pub const IMAGE_SINGLE_TIMEOUT_MS: u32 = 45_000;
pub const IMAGE_FALLBACK_STEP_TIMEOUT_MS: u32 = 16_000;
/// 内联返回 MCP `image` 内容块的最大原始字节数（5 MiB）。
pub const MAX_INLINE_IMAGE_BYTES: usize = 5 * 1024 * 1024;
/// 单次生图最多张数。
pub const MAX_DRAWINGS: u64 = 4;
/// 视频时长最小/最大秒数。
pub const MIN_VIDEO_SECONDS: u64 = 1;
pub const MAX_VIDEO_SECONDS: u64 = 15;
/// 外部图片引用 URL 最大长度。
pub const MAX_REF_URL_CHARS: usize = 4096;
/// `data:image/...;base64,...` 引用最大长度（约 10 MiB Base64）。
pub const MAX_DATA_URL_CHARS: usize = 14 * 1024 * 1024;

/// `_meta` 协议键常量（与主仓网关约定一致）。
pub const META_PENDING: &str = "zenpie/pending";
pub const META_MEDIA_BLOBS: &str = "zenpie/media_blobs";
pub const META_FILES: &str = "zenpie/files";
pub const META_VIDEO_STREAM: &str = "zenpie/video_stream";
pub const META_TELEMETRY: &str = "zenpie/telemetry";

/// 调用方可用媒体模型条目（由宿主经 `ctx.available_media_models` 下发）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AvailableMediaModel {
    /// 逻辑模型 ID（如 `openai/gpt-image-1`、`volcengine/doubao-seedream-5-0-260128` 或裸模型名）。
    pub id: String,
    /// 归属的 `Slot::Provider` 插件 ID（如 `provider-openai`、`provider-gemini`、`provider-volcengine`）。
    pub provider_plugin_id: String,
    /// 供应商 ID（传给 `provider::call` 的 `provider-id`；省略时从 `id` 前缀或插件 ID 推导）。
    pub provider_id: String,
    /// KeyPool 池名（缺省与 `provider_id` 相同）。
    pub pool: String,
    /// 发给上游供应商的实际模型名（剥离 `<provider>/` 前缀）。
    pub upstream_model: String,
    /// 输出模态（`image` / `video` / `text`）。
    pub output_modalities: Vec<String>,
    /// 宿主可选透传的模型支持协议（如 `["gemini"]`、`["openai"]`、`["images"]`）。
    pub protocols: Vec<String>,
    /// 宿主可选透传的首选协议/API 提示。
    pub preferred_api: Option<String>,
}

impl AvailableMediaModel {
    /// 是否支持图像生成。
    pub fn supports_image(&self) -> bool {
        self.output_modalities
            .iter()
            .any(|m| m.eq_ignore_ascii_case("image"))
    }

    /// 是否支持视频生成。
    pub fn supports_video(&self) -> bool {
        self.output_modalities
            .iter()
            .any(|m| m.eq_ignore_ascii_case("video"))
    }
}

/// 从 `ctx.available_media_models` 解析当前调用方 API Key 允许使用的媒体模型列表。
pub fn parse_available_media_models(ctx: &Value) -> Vec<AvailableMediaModel> {
    ctx.get("available_media_models")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let id = str_of(item, "id").trim().to_string();
                    let provider_plugin_id = str_of(item, "provider_plugin_id").trim().to_string();
                    if id.is_empty() || provider_plugin_id.is_empty() {
                        return None;
                    }
                    let explicit_provider = str_of(item, "provider_id").trim();
                    let (inferred_provider, inferred_model) = match id.split_once('/') {
                        Some((p, m)) if !p.is_empty() && !m.is_empty() => (p, m),
                        _ => (
                            provider_plugin_id
                                .strip_prefix("provider-")
                                .unwrap_or(&provider_plugin_id),
                            id.as_str(),
                        ),
                    };
                    let provider_id = if explicit_provider.is_empty() {
                        inferred_provider.to_string()
                    } else {
                        explicit_provider.to_string()
                    };
                    let explicit_pool = str_of(item, "pool").trim();
                    let pool = if explicit_pool.is_empty() {
                        provider_id.clone()
                    } else {
                        explicit_pool.to_string()
                    };
                    let explicit_upstream = str_of(item, "upstream_model").trim();
                    let upstream_model = if explicit_upstream.is_empty() {
                        inferred_model.to_string()
                    } else {
                        explicit_upstream.to_string()
                    };
                    let output_modalities: Vec<String> = item
                        .get("output_modalities")
                        .and_then(Value::as_array)
                        .map(|mods| {
                            mods.iter()
                                .filter_map(|v| {
                                    v.as_str()
                                        .map(|s| s.trim().to_ascii_lowercase())
                                        .filter(|s| !s.is_empty())
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    let protocols: Vec<String> = item
                        .get("protocols")
                        .and_then(Value::as_array)
                        .map(|ps| {
                            ps.iter()
                                .filter_map(|v| {
                                    v.as_str()
                                        .map(|s| s.trim().to_ascii_lowercase())
                                        .filter(|s| !s.is_empty())
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    let preferred_api = item
                        .get("preferred_api")
                        .and_then(Value::as_str)
                        .map(|s| s.trim().to_ascii_lowercase())
                        .filter(|s| !s.is_empty());
                    Some(AvailableMediaModel {
                        id,
                        provider_plugin_id,
                        provider_id,
                        pool,
                        upstream_model,
                        output_modalities,
                        protocols,
                        preferred_api,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

pub fn validate_media_ref(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("参考图片不能为空".into());
    }
    if trimmed
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case("data:"))
    {
        if trimmed.len() > MAX_DATA_URL_CHARS {
            return Err("参考图片 data URL 体积超过上限".into());
        }
        let Some((header, payload)) = trimmed.split_once(',') else {
            return Err("参考图片 data URL 缺少逗号分隔符".into());
        };
        if payload.trim().is_empty() {
            return Err("参考图片 data URL 缺少数据内容".into());
        }
        let header_lower = header.to_ascii_lowercase();
        let meta = header_lower.strip_prefix("data:").unwrap_or_default();
        let mut parts = meta.split(';');
        let mime = parts.next().unwrap_or_default().trim();
        let has_base64 = parts.any(|p| p.trim() == "base64");
        if !mime.starts_with("image/") || mime.contains("svg") || !has_base64 {
            return Err("仅支持非 SVG 的 data:image/<type>;base64,... 格式参考图片".into());
        }
        return Ok(trimmed.to_string());
    }
    if validate_public_https_url(trimmed, MAX_REF_URL_CHARS).is_some() {
        return Ok(trimmed.to_string());
    }
    Err(
        "参考图片只接受公网 https:// URL 或 data:image/...;base64,...（网关侧不读取本机路径）"
            .into(),
    )
}

fn default_model_setting(settings: &Value, key: &str) -> Option<String> {
    settings
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn model_property_schema(is_video: bool, ctx: &Value, settings: &Value) -> Value {
    let models: Vec<String> = parse_available_media_models(ctx)
        .into_iter()
        .filter(|m| {
            if is_video {
                m.supports_video()
            } else {
                m.supports_image()
            }
        })
        .map(|m| m.id)
        .collect();
    let setting_key = if is_video {
        "default_video_model"
    } else {
        "default_image_model"
    };
    let configured_default = default_model_setting(settings, setting_key);
    let kind = if is_video { "video" } else { "image" };
    let mut desc = format!("Optional {kind} model id (e.g. provider/model).");
    if let Some(def) = configured_default
        .as_deref()
        .or_else(|| models.first().map(String::as_str))
    {
        desc.push_str(&format!(" Default: {def}."));
    }
    let mut prop = json!({
        "type": "string",
        "description": desc,
    });
    if !models.is_empty() {
        prop["enum"] = json!(models);
    }
    prop
}

/// 构造单个工具的完整 `Slot::Tools` 描述（动态按调用方可用模型收窄 `model` 枚举）。
pub fn tool_descriptor(tool: &str, ctx: &Value, settings: &Value) -> Result<Value, PluginError> {
    const IMAGE_SRC_HINT: &str = "public https:// URLs or data:image/...;base64,... strings";
    match tool {
        GENERATE_IMAGE => Ok(json!({
            "name": GENERATE_IMAGE,
            "title": "Generate Image",
            "description": "Generate an image from a text prompt, or edit/combine reference_images, using an image model configured in ZenPie. Returns the image inline (when <= 5 MiB) and/or a temporary signed download URL. If still running after ~20s, returns a job id to poll with generation_result.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "prompt": {"type": "string", "minLength": 1, "description": "What to draw, or how to change the reference images."},
                    "model": model_property_schema(false, ctx, settings),
                    "size": {"type": "string", "description": "WIDTHxHEIGHT (e.g. 1024x1024, 1536x1024, 1024x1536) or aspect ratio (e.g. 16:9)."},
                    "n": {"type": "integer", "minimum": 1, "maximum": MAX_DRAWINGS, "description": "How many images to generate (1-4, default 1)."},
                    "reference_images": {
                        "type": "array",
                        "items": {"type": "string"},
                        "description": format!("Images to edit or draw from: {IMAGE_SRC_HINT}.")
                    },
                    "quality": {"type": "string", "description": "low, medium, high, xhigh, max, or auto (when supported by the model)."},
                    "complexity": {"type": "string", "description": "low, medium, or high detail level (when supported by the model)."},
                    "background": {"type": "string", "description": "transparent, opaque, or auto (when supported by the model)."},
                    "resolution": {"type": "string", "enum": ["1K", "2K", "4K", "auto"], "description": "Output resolution tier: 1K, 2K, 4K, or auto."}
                },
                "required": ["prompt"]
            },
            "annotations": {
                "readOnlyHint": false,
                "destructiveHint": false,
                "openWorldHint": true
            },
            "category": "media",
            "category_label": "媒体生成",
            "keywords": [
                "image", "draw", "paint", "picture", "photo", "illustration", "edit",
                "生图", "画图", "图片", "修图", "绘图", "配图"
            ]
        })),
        GENERATE_VIDEO => Ok(json!({
            "name": GENERATE_VIDEO,
            "title": "Generate Video",
            "description": "Generate a short video from a text prompt (optionally starting from a first-frame image or reference_images) using a video model configured in ZenPie. Waits up to ~20s and returns either the signed mp4 download URL or a job id to poll with generation_result.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "prompt": {"type": "string", "minLength": 1, "description": "What happens in the video: subject, motion, and camera."},
                    "model": model_property_schema(true, ctx, settings),
                    "seconds": {"type": "integer", "minimum": MIN_VIDEO_SECONDS, "maximum": MAX_VIDEO_SECONDS, "description": "Video length in whole seconds (1-15)."},
                    "size": {"type": "string", "description": "Aspect ratio (16:9, 9:16, 1:1, 4:3, 3:4, 3:2, 2:3) or WIDTHxHEIGHT (e.g. 1280x720)."},
                    "image": {"type": "string", "description": format!("Optional first-frame image to animate: {IMAGE_SRC_HINT}.")},
                    "reference_images": {
                        "type": "array",
                        "items": {"type": "string"},
                        "description": format!("Optional subject reference images: {IMAGE_SRC_HINT}.")
                    }
                },
                "required": ["prompt"]
            },
            "annotations": {
                "readOnlyHint": false,
                "destructiveHint": false,
                "openWorldHint": true
            },
            "category": "media",
            "category_label": "媒体生成",
            "keywords": [
                "video", "movie", "clip", "animate", "motion",
                "生视频", "视频", "动画", "短片"
            ]
        })),
        GENERATION_RESULT => Ok(json!({
            "name": GENERATION_RESULT,
            "title": "Generation Result",
            "description": "Wait for a pending image or video job returned by generate_image or generate_video (up to ~20s per call). If still running, call again with the same id instead of regenerating.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "id": {"type": "string", "minLength": 1, "description": "The pending job id returned by generate_image or generate_video."}
                },
                "required": ["id"]
            },
            "annotations": {
                "readOnlyHint": true,
                "destructiveHint": false,
                "openWorldHint": false
            },
            "category": "media",
            "category_label": "媒体生成",
            "keywords": [
                "result", "status", "poll", "job", "image", "video",
                "生成结果", "进度", "查询"
            ]
        })),
        other => Err(PluginError::invalid_input(format!(
            "tools-media-gen 未知工具 `{other}`"
        ))),
    }
}

/// `tools#discover-tools` 返回值：`{"plugin_description": ..., "category_label": ..., "tools": [...]}`。
pub fn discover_tools_response(ctx: &Value, settings: &Value) -> Value {
    let tools: Vec<Value> = TOOLS
        .iter()
        .filter_map(|t| tool_descriptor(t, ctx, settings).ok())
        .collect();
    json!({
        "plugin_description": "复用已配置供应商模型生成图片与短视频，支持参考图编辑与异步任务轮询。",
        "category_label": "媒体生成",
        "tools": tools,
    })
}

zenpie_plugin::abi_section!("tools-plugin");
zenpie_plugin::export!("tools", "discover-tools", discover_tools);
zenpie_plugin::export!("tools", "load-tool-schema", load_tool_schema);
zenpie_plugin::export!("tools", "call-tool", call_tool);
zenpie_plugin::export!("ui-decl", "describe", ui_describe);
zenpie_plugin::export!("ui-decl", "render-view", ui_describe);
zenpie_plugin::export!("ui-decl", "invoke-action", invoke_action);

#[cfg(target_arch = "wasm32")]
use wasm::{call_tool, discover_tools, invoke_action, load_tool_schema, ui_describe};

#[cfg(not(target_arch = "wasm32"))]
fn discover_tools(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn load_tool_schema(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn call_tool(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn ui_describe(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn invoke_action(_: Value) -> Option<Value> {
    None
}
