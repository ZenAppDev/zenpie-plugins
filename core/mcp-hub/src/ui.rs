//! `mcp-hub` 声明式界面定义（`zenpie-decl 1.1`，向后兼容 `1.0` `layout` + `nodes`）。
//!
//! 除只读服务/工具/对等节点表格外，完整声明：
//! - `status`（`StatusView`）：已配置 MCP 服务统计；
//! - `actions`（`Vec<ActionSpec>`）：`paste_mcp_import`、`add_mcp_server`、`edit_mcp_server`，
//!   由桌面端通过通用 `zenpie-decl` 表单引擎渲染，无需在核心硬编码 HTTP/stdio 字段布局。

use serde_json::Value;
use zenpie_decl::{LoadMode, Targets, assignments_of};

use crate::{
    PEER_PREFIX, ServerTransport, TOOL_PREFIX, assignment, cat2, parse_static_json, servers, u_str,
};

fn assignment_rows_with_prefix(settings: &Value, prefix: &str) -> Vec<Value> {
    assignments_of(settings)
        .into_iter()
        .filter_map(|a| {
            let stripped = a.id.strip_prefix(prefix)?.to_string();
            let who = match &a.targets {
                Targets::Global => "全局默认".to_string(),
                Targets::Specific { agents } => cat2(&u_str(agents.len()), " 款工具"),
                _ => "—".to_string(),
            };
            Some(Value::Array(vec![
                Value::String(stripped),
                Value::String((if a.enabled { "已启用" } else { "未启用" }).to_string()),
                Value::String(who),
                Value::String(
                    (if a.load_mode == LoadMode::Dynamic {
                        "按需加载"
                    } else {
                        "常驻加载"
                    })
                    .to_string(),
                ),
            ]))
        })
        .collect()
}

fn status_view(http_count: usize, stdio_count: usize) -> Value {
    let total = http_count + stdio_count;
    let tone = if total > 0 { "ok" } else { "neutral" };
    let summary = if total == 0 {
        "尚未配置 MCP 服务".to_string()
    } else {
        cat2(
            &cat2("已配置 ", &u_str(total)),
            &cat2(
                " 个 MCP 服务（",
                &cat2(
                    &u_str(http_count),
                    &cat2(" 个 HTTP · ", &cat2(&u_str(stdio_count), " 个 stdio）")),
                ),
            ),
        )
    };
    jobj!(
        "summary": summary,
        "tone": tone,
        "items": vec![
            jobj!("label": "MCP 服务", "value": cat2(&u_str(total), " 个"), "tone": tone),
            jobj!("label": "HTTP / 回环", "value": cat2(&u_str(http_count), " 个"), "tone": "neutral"),
            jobj!("label": "本机 stdio", "value": cat2(&u_str(stdio_count), " 个"), "tone": "neutral"),
        ],
    )
}

const MCP_ACTIONS_JSON: &str = r#"[{"id":"paste_mcp_import","label":"粘贴导入","description":"支持 mcpServers JSON、HTTP / HTTPS 地址（含内网与本机）、curl 或 claude mcp add 命令，明文密钥自动脱敏提取。","style":"primary","inputs":[{"key":"raw","label":"粘贴 MCP 配置、地址或命令","kind":{"type":"multiline_text"},"required":true,"placeholder":"{\"mcpServers\": {\"context7\": {\"url\": \"https://mcp.context7.com/mcp\"}}} 或 http://mcp.corp.internal:8080/mcp","description":"支持多服务 JSON（HTTP / 本机 stdio）、https:// 或 http:// 地址（含内网与 localhost）、curl 与 claude mcp add 命令。"}]},{"id":"add_mcp_server","label":"手动添加 MCP","description":"配置 HTTP / HTTPS（支持 OAuth 2.1 与加密请求头）或本机 stdio MCP 服务。","style":"default","inputs":[{"key":"transport","label":"传输方式","kind":{"type":"select","options":[{"value":"http","label":"HTTP / HTTPS"},{"value":"stdio","label":"本机 stdio 命令"}]},"default":"http","required":true},{"key":"label","label":"显示名称","kind":{"type":"text"},"placeholder":"例如 Context7 或内网代码检索服务"},{"key":"id","label":"服务 ID","kind":{"type":"text"},"advanced":true,"placeholder":"留空时自动生成（仅字母、数字与 - _ .）"},{"key":"url","label":"服务地址","kind":{"type":"text"},"required":true,"placeholder":"https://... 或 http://...","visible_when":{"field":"transport","equals":"http"}},{"key":"command","label":"启动命令","kind":{"type":"text"},"required":true,"placeholder":"例如 npx / uvx / python","visible_when":{"field":"transport","equals":"stdio"}},{"key":"args","label":"启动参数","kind":{"type":"string_list"},"description":"每行一个参数，不经过 shell 解析","visible_when":{"field":"transport","equals":"stdio"}}]},{"id":"edit_mcp_server","label":"编辑 MCP 服务","description":"更新 MCP 服务的名称、端点、OAuth 或启动参数。","style":"default","inputs":[{"key":"label","label":"显示名称","kind":{"type":"text"},"placeholder":"例如 Context7 或内网代码检索服务"},{"key":"url","label":"服务地址","kind":{"type":"text"},"required":true,"placeholder":"https://... 或 http://...","visible_when":{"field":"transport","equals":"http"}},{"key":"command","label":"启动命令","kind":{"type":"text"},"required":true,"placeholder":"例如 npx / uvx / python","visible_when":{"field":"transport","equals":"stdio"}},{"key":"args","label":"启动参数","kind":{"type":"string_list"},"description":"每行一个参数，不经过 shell 解析","visible_when":{"field":"transport","equals":"stdio"}}]}]"#;

const OAUTH_ACTION_FIELDS_JSON: &str = r#"[{"key":"auth_mode","label":"认证方式","kind":{"type":"select","options":[{"value":"none","label":"免鉴权"},{"value":"headers","label":"请求头 / API Key"},{"value":"oauth","label":"OAuth 2.1 浏览器登录"}]},"default":"none","visible_when":{"field":"transport","equals":"http"}},{"key":"oauth_client_id","label":"OAuth Client ID（选填）","kind":{"type":"text"},"advanced":true,"placeholder":"支持 DCR 可留空；自建 OAuth App 时填写","visible_when":{"field":"auth_mode","equals":"oauth"}},{"key":"oauth_callback_port","label":"OAuth 固定回调端口（选填）","kind":{"type":"text"},"advanced":true,"placeholder":"留空自动分配（1~65535）","visible_when":{"field":"auth_mode","equals":"oauth"}},{"key":"oauth_scopes","label":"OAuth Scopes（选填）","kind":{"type":"text"},"advanced":true,"placeholder":"留空自动协商，空格分隔","visible_when":{"field":"auth_mode","equals":"oauth"}}]"#;

#[inline(never)]
fn build_mcp_actions() -> Value {
    let mut actions = parse_static_json(MCP_ACTIONS_JSON);
    let extra = parse_static_json(OAUTH_ACTION_FIELDS_JSON);
    let extra_slice = extra.as_array().map(Vec::as_slice).unwrap_or(&[]);
    if let Some(arr) = actions.as_array_mut() {
        for idx in [1usize, 2usize] {
            if let Some(inputs) = arr
                .get_mut(idx)
                .and_then(|a| a.get_mut("inputs"))
                .and_then(Value::as_array_mut)
                && let Some(pos) = inputs
                    .iter()
                    .position(|f| f.get("key").and_then(Value::as_str) == Some("url"))
            {
                inputs.splice(pos + 1..pos + 1, extra_slice.iter().cloned());
            }
        }
    }
    actions
}

/// 设置页（`PluginUiDescribe`：MasterDetail 只读视图 + `1.1` 状态摘要与表单动作）。
pub fn describe(settings: &Value) -> Value {
    let list = servers(settings);
    let mut http_count = 0usize;
    let mut stdio_count = 0usize;
    let rows: Vec<Value> = list
        .iter()
        .map(|s| {
            match &s.transport {
                ServerTransport::Http { .. } => http_count += 1,
                ServerTransport::Stdio { .. } => stdio_count += 1,
            }
            let a = assignment(settings, &s.id);
            let who = match &a.targets {
                Targets::Global => "全局默认".to_string(),
                Targets::Specific { agents } => cat2(&u_str(agents.len()), " 款工具"),
                _ => "—".to_string(),
            };
            Value::Array(vec![
                Value::String(s.label.clone()),
                Value::String(s.display_address()),
                Value::String(who),
                Value::String(
                    (if a.load_mode == LoadMode::Dynamic {
                        "按需加载"
                    } else {
                        "常驻加载"
                    })
                    .to_string(),
                ),
            ])
        })
        .collect();
    let mut page = parse_static_json(
        r#"{"layout":"master_detail","nodes":[{"type":"table","columns":["服务","地址","可用工具","加载方式"],"rows":[]},{"type":"section","title":"插件反射工具（Slot::Tools，未勾选默认不加载）","children":[{"type":"table","columns":["插件工具","状态","可用工具","加载方式"],"rows":[]}]},{"type":"section","title":"远程服务器工具（未勾选的服务器默认不加载）","children":[{"type":"table","columns":["远程服务器","状态","可用工具","加载方式"],"rows":[]}]}]}"#,
    );
    page["nodes"][0]["rows"] = Value::Array(rows);
    page["nodes"][1]["children"][0]["rows"] =
        Value::Array(assignment_rows_with_prefix(settings, TOOL_PREFIX));
    page["nodes"][2]["children"][0]["rows"] =
        Value::Array(assignment_rows_with_prefix(settings, PEER_PREFIX));
    page["status"] = status_view(http_count, stdio_count);
    page["actions"] = build_mcp_actions();
    page
}
