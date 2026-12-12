//! `tools-browser` 的 `zenpie-decl` 1.1 声明式界面描述与界面动作执行。

use serde_json::{Value, json};
use zenpie_decl::{
    ActionSpec, ActionStyle, ConfigSchema, FieldKind, FieldSpec, PageLayout, PluginUiDescribe,
    SelectOption, StatusItem, StatusTone, StatusView,
};
use zenpie_plugins_kit::str_of;

use crate::engine::{BrowserConnection, BrowserIo, parse_connections};
use crate::media::MediaSettings;

/// UI 动作标识常量。
pub const UI_ACTION_INSTALL: &str = "install";
pub const UI_ACTION_DOWNLOAD_ZIP: &str = "download_zip";
pub const UI_ACTION_REFRESH_STATUS: &str = "refresh_status";

fn select_opts(items: &[(&str, &str)]) -> Vec<SelectOption> {
    items
        .iter()
        .map(|(v, l)| SelectOption {
            value: (*v).into(),
            label: (*l).into(),
            description: None,
        })
        .collect()
}

/// 提取插件设置中的 `gateway_url`（空白视作未设置）。
pub fn configured_gateway_url(settings: &Value) -> Option<String> {
    settings
        .get("gateway_url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn format_browser_summary(conns: &[BrowserConnection]) -> String {
    if conns.is_empty() {
        return "无在线扩展".into();
    }
    conns
        .iter()
        .map(|c| {
            let name = c.short_name();
            if c.version.is_empty() {
                format!("{} ({name})", c.conn_id)
            } else {
                format!("{} ({name} v{})", c.conn_id, c.version)
            }
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

/// 结合宿主在线连接与扩展部署状态构造 `ui-decl` 1.1 界面描述。
pub fn describe_ui(
    settings: &Value,
    connections: &[BrowserConnection],
    ext_status: Option<&Value>,
) -> PluginUiDescribe {
    let media = MediaSettings::from_settings(settings);
    let custom_gw = configured_gateway_url(settings);
    let effective_gw = custom_gw
        .as_deref()
        .or_else(|| {
            ext_status
                .and_then(|s| s.get("gateway_url").or_else(|| s.get("ws_url")))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or("自动跟随当前网关");

    let installed = ext_status
        .and_then(|s| s.get("installed"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let install_dir = ext_status
        .and_then(|s| s.get("install_dir"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let ext_version = ext_status
        .and_then(|s| s.get("version"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let deploy_text = match (installed, install_dir, ext_version) {
        (true, Some(dir), Some(ver)) => format!("已部署 v{ver}（{dir}）"),
        (true, Some(dir), None) => format!("已部署（{dir}）"),
        (true, None, Some(ver)) => format!("已部署 v{ver}"),
        (true, None, None) => "已部署到本地目录".into(),
        (false, _, _) => "尚未部署（点击下方「部署扩展到本地目录」或下载 ZIP）".into(),
    };

    let online = !connections.is_empty();
    let mut notices = Vec::new();
    if let Some(url) = &custom_gw
        && !(url.starts_with("http://")
            || url.starts_with("https://")
            || url.starts_with("ws://")
            || url.starts_with("wss://"))
    {
        notices.push("「网关地址」应以 http://、https://、ws:// 或 wss:// 开头。".into());
    }
    if !online {
        notices.push(
            "当前暂无已连接的浏览器扩展：本机浏览器请点击「部署扩展到本地目录」并在 chrome://extensions 加载已解压扩展；远程或 Docker 场景请使用「打包下载扩展 ZIP」。"
                .into(),
        );
    }

    let fields = vec![
        FieldSpec {
            key: "gateway_url".into(),
            label: "网关地址（gateway_url）".into(),
            description: Some(
                "可选；留空自动使用当前网关推理面地址。写入本地扩展配置或打包远程 ZIP 时使用。"
                    .into(),
            ),
            group: Some("连接与扩展".into()),
            kind: FieldKind::Text,
            placeholder: Some("http://127.0.0.1:3625".into()),
            ..FieldSpec::default()
        },
        FieldSpec {
            key: "screenshot_max_side".into(),
            label: "截图最长边上限（px）".into(),
            description: Some("截图缩放后输出 JPEG 的最长边像素上限（默认 1024）。".into()),
            group: Some("截图设置".into()),
            kind: FieldKind::Integer {
                min: Some(256),
                max: Some(2048),
            },
            default: Some(json!(1024)),
            ..FieldSpec::default()
        },
        FieldSpec {
            key: "screenshot_quality".into(),
            label: "截图 JPEG 质量".into(),
            description: Some("JPEG 压缩质量（40–95，默认 75）。".into()),
            group: Some("截图设置".into()),
            kind: FieldKind::Integer {
                min: Some(40),
                max: Some(95),
            },
            default: Some(json!(75)),
            ..FieldSpec::default()
        },
        FieldSpec {
            key: "recording_max_side".into(),
            label: "录屏最长边上限（px）".into(),
            description: Some(
                "录屏单帧缩放后的最长边像素上限（默认 800，自动附带底部动作条）。".into(),
            ),
            group: Some("录屏设置".into()),
            kind: FieldKind::Integer {
                min: Some(320),
                max: Some(1280),
            },
            default: Some(json!(800)),
            ..FieldSpec::default()
        },
        FieldSpec {
            key: "recording_max_frames".into(),
            label: "单次录屏最大帧数".into(),
            description: Some("防止长会话耗尽沙箱内存的帧数硬上限（5–120，默认 60）。".into()),
            group: Some("录屏设置".into()),
            kind: FieldKind::Integer {
                min: Some(5),
                max: Some(120),
            },
            default: Some(json!(60)),
            ..FieldSpec::default()
        },
        FieldSpec {
            key: "recording_default_format".into(),
            label: "录屏默认导出格式".into(),
            description: Some("调用 record_stop 未指定 format 时使用的默认输出格式。".into()),
            group: Some("录屏设置".into()),
            kind: FieldKind::Select {
                options: select_opts(&[("mp4", "MP4 (H.264)"), ("gif", "GIF 动图")]),
            },
            default: Some(json!("mp4")),
            ..FieldSpec::default()
        },
        FieldSpec {
            key: "recording_max_mb".into(),
            label: "录屏帧缓存上限（MiB）".into(),
            description: Some(
                "单次录屏保存在宿主内存中的 JPEG 帧总容量上限（1–10 MiB，默认 8）。".into(),
            ),
            group: Some("录屏设置".into()),
            kind: FieldKind::Integer {
                min: Some(1),
                max: Some(10),
            },
            default: Some(json!(8)),
            advanced: true,
            ..FieldSpec::default()
        },
    ];

    let actions = vec![
        ActionSpec {
            id: UI_ACTION_INSTALL.into(),
            label: "部署扩展到本地目录".into(),
            description: Some(
                "释放内置 MV3 扩展并生成带受限 Browser Key 的 zenpie-config.js，随后在 chrome://extensions 加载。"
                    .into(),
            ),
            style: ActionStyle::Primary,
            inputs: vec![FieldSpec {
                key: "rotate_key".into(),
                label: "轮换 Browser Key".into(),
                kind: FieldKind::Bool,
                default: Some(json!(false)),
                ..FieldSpec::default()
            }],
            ..ActionSpec::default()
        },
        ActionSpec {
            id: UI_ACTION_DOWNLOAD_ZIP.into(),
            label: "打包下载扩展 ZIP".into(),
            description: Some(
                "生成带受限 Browser Key 的扩展 ZIP 包下载入口（适用于 Docker 或远程浏览器）。"
                    .into(),
            ),
            style: ActionStyle::Default,
            inputs: vec![FieldSpec {
                key: "rotate_key".into(),
                label: "轮换 Browser Key".into(),
                kind: FieldKind::Bool,
                default: Some(json!(false)),
                ..FieldSpec::default()
            }],
            ..ActionSpec::default()
        },
        ActionSpec {
            id: UI_ACTION_REFRESH_STATUS.into(),
            label: "刷新在线状态".into(),
            description: Some("实时查询当前已连接的浏览器扩展实例与本地部署状态。".into()),
            style: ActionStyle::Default,
            ..ActionSpec::default()
        },
    ];

    let status = StatusView {
        summary: Some(if online {
            format!("在线 · 已连接 {} 个浏览器扩展", connections.len())
        } else {
            "离线 · 尚未检测到已连接的浏览器扩展".into()
        }),
        tone: if online {
            StatusTone::Ok
        } else {
            StatusTone::Warn
        },
        items: vec![
            StatusItem {
                label: "扩展在线状态".into(),
                value: if online {
                    format!("在线（{} 个连接）", connections.len())
                } else {
                    "离线".into()
                },
                tone: if online {
                    StatusTone::Ok
                } else {
                    StatusTone::Warn
                },
                mono: false,
            },
            StatusItem {
                label: "已连接浏览器".into(),
                value: format_browser_summary(connections),
                tone: if online {
                    StatusTone::Ok
                } else {
                    StatusTone::Neutral
                },
                mono: true,
            },
            StatusItem {
                label: "网关地址".into(),
                value: effective_gw.to_string(),
                tone: StatusTone::Neutral,
                mono: true,
            },
            StatusItem {
                label: "扩展部署".into(),
                value: deploy_text,
                tone: if installed {
                    StatusTone::Ok
                } else {
                    StatusTone::Neutral
                },
                mono: false,
            },
            StatusItem {
                label: "截图与录屏策略".into(),
                value: format!(
                    "截图 ≤{}px JPEG(Q{}) · 录屏 ≤{}px / 最多 {} 帧 / 默认 {}",
                    media.screenshot_max_side,
                    media.screenshot_quality,
                    media.recording_max_side,
                    media.recording_max_frames,
                    media.default_format.to_ascii_uppercase()
                ),
                tone: StatusTone::Neutral,
                mono: false,
            },
        ],
        notices,
    };

    PluginUiDescribe {
        layout: Some(PageLayout::FormSettings),
        config_schema: Some(ConfigSchema {
            title: Some("受控浏览器控制（tools-browser）".into()),
            description: Some(
                "通过宿主的受控 WebSocket 中继安全复用你的本机或远程浏览器会话；导出单个 browser MCP 工具（27 项操作），支持无障碍快照、截图与 GIF/MP4 录屏。"
                    .into(),
            ),
            module: Some("default".into()),
            fields,
            actions: Vec::new(),
        }),
        actions,
        status: Some(status),
        ..PluginUiDescribe::default()
    }
}

/// 采集当前在线连接与扩展状态并生成 `ui-decl` 1.1 JSON。
pub fn describe_ui_live(io: &dyn BrowserIo, settings: &Value) -> PluginUiDescribe {
    let conns = io
        .browser_list(&json!({}))
        .ok()
        .map(|v| parse_connections(&v))
        .unwrap_or_default();
    let ext_status = io.browser_ext_control(&json!({"action": "status"})).ok();
    describe_ui(settings, &conns, ext_status.as_ref())
}

fn action_bool_input(call: &Value, key: &str) -> bool {
    call.pointer(&format!("/inputs/{key}"))
        .or_else(|| call.pointer(&format!("/payload/{key}")))
        .or_else(|| call.get(key))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

fn action_gateway_override(call: &Value, settings: &Value) -> Option<String> {
    call.pointer("/inputs/gateway_url")
        .or_else(|| call.pointer("/payload/gateway_url"))
        .or_else(|| call.get("gateway_url"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| configured_gateway_url(settings))
}

/// 执行 `ui-decl#invoke-action` 动作（`install` / `download_zip` / `zip` / `refresh_status` / `status`）。
pub fn execute_ui_action(
    io: &dyn BrowserIo,
    call: &Value,
    settings: &Value,
) -> Result<Value, String> {
    let action = str_of(call, "action").trim();
    match action {
        UI_ACTION_INSTALL => {
            let mut cmd = serde_json::Map::new();
            cmd.insert("action".into(), json!("install"));
            if let Some(gw) = action_gateway_override(call, settings) {
                cmd.insert("gateway_url".into(), json!(gw));
            }
            if action_bool_input(call, "rotate_key") {
                cmd.insert("rotate_key".into(), json!(true));
            }
            let res = io.browser_ext_control(&Value::Object(cmd))?;
            let dir = str_of(&res, "install_dir");
            let message = if !str_of(&res, "message").is_empty() {
                str_of(&res, "message").to_string()
            } else if !dir.is_empty() {
                format!(
                    "扩展已部署至 `{dir}`，请在 chrome://extensions 中选择「加载已解压的扩展程序」。"
                )
            } else {
                "扩展已部署到本地目录。".into()
            };
            Ok(json!({
                "ok": true,
                "action": UI_ACTION_INSTALL,
                "install_dir": res.get("install_dir").cloned().unwrap_or(Value::Null),
                "version": res.get("version").cloned().unwrap_or(Value::Null),
                "ws_url": res.get("ws_url").cloned().unwrap_or(Value::Null),
                "key_id": res.get("key_id").cloned().unwrap_or(Value::Null),
                "message": message,
            }))
        }
        UI_ACTION_DOWNLOAD_ZIP | "zip" => {
            let mut cmd = serde_json::Map::new();
            cmd.insert("action".into(), json!("zip"));
            if let Some(gw) = action_gateway_override(call, settings) {
                cmd.insert("gateway_url".into(), json!(gw));
            }
            if action_bool_input(call, "rotate_key") {
                cmd.insert("rotate_key".into(), json!(true));
            }
            let res = io.browser_ext_control(&Value::Object(cmd))?;
            let download_path = str_of(&res, "download_path");
            let effective_path = if download_path.is_empty() {
                "/api/v1/browser/extension.zip"
            } else {
                download_path
            };
            let message = if !str_of(&res, "message").is_empty() {
                str_of(&res, "message").to_string()
            } else {
                format!("扩展 ZIP 已准备就绪，可通过 `{effective_path}` 下载并在浏览器中解压加载。")
            };
            let mut out = json!({
                "ok": true,
                "action": UI_ACTION_DOWNLOAD_ZIP,
                "download_path": effective_path,
                "filename": res.get("filename").cloned().unwrap_or_else(|| json!("zenpie-browser-extension.zip")),
                "size_bytes": res.get("size_bytes").cloned().unwrap_or(Value::Null),
                "sha256": res.get("sha256").cloned().unwrap_or(Value::Null),
                "ws_url": res.get("ws_url").cloned().unwrap_or(Value::Null),
                "key_id": res.get("key_id").cloned().unwrap_or(Value::Null),
                "message": message,
            });
            if let Some(b64) = res.get("data_b64").filter(|v| v.is_string()) {
                out["data_b64"] = b64.clone();
            }
            Ok(out)
        }
        UI_ACTION_REFRESH_STATUS | "status" => {
            let conns = io
                .browser_list(&json!({}))
                .map(|v| parse_connections(&v))
                .unwrap_or_default();
            let ext = io
                .browser_ext_control(&json!({"action": "status"}))
                .unwrap_or(Value::Null);
            Ok(json!({
                "ok": true,
                "action": UI_ACTION_REFRESH_STATUS,
                "connected": !conns.is_empty(),
                "connections_count": conns.len(),
                "extension": ext,
                "message": if conns.is_empty() {
                    "当前无在线浏览器扩展连接。".to_string()
                } else {
                    format!("当前在线 {} 个浏览器扩展连接。", conns.len())
                },
            }))
        }
        other => Err(format!("tools-browser 不支持界面动作 `{other}`")),
    }
}
