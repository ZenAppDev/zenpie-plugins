//! ChatGPT Codex 声明式设置页（`zenpie-decl 1.1`）。

use serde_json::Value;

use crate::Settings;

/// 紧凑静态声明模板（运行时仅回填动态地址），避免巨型 `json!` 宏展开膨胀 Wasm 体积。
const UI_TEMPLATE: &str = r#"{"layout":"form_settings","nodes":[{"type":"key_value","label":"登录方式","value":"ChatGPT 设备码登录 / 浏览器 PKCE 登录"},{"type":"key_value","label":"凭据保存","value":"加密保存在本机密钥库（provider-codex/codex）"},{"type":"key_value","label":"上游协议","value":"OpenAI Responses（/v1/responses，支持协议桥自动互转）"}],"config_schema":{"title":"ChatGPT Codex 设置","description":"使用 ChatGPT 订阅账号进行 OAuth 登录，自动刷新令牌并同步可用模型与配额。","module":"default","fields":[{"key":"codex_token","label":"ChatGPT Codex 登录凭据","description":"完成 OAuth 登录后自动加密保存在本机密钥库中（也支持粘贴 Codex CLI auth.json）。","group":"账号登录","kind":{"type":"secret","pool":"codex"}},{"key":"models","label":"模型白名单","description":"可选：仅展示列表中的模型（留空则展示账号全部可用模型）。","group":"可选设置","kind":{"type":"string_list"},"advanced":true},{"key":"client_id","label":"OAuth Client ID","description":"默认使用官方公开 Codex Client ID，通常无需修改。","group":"高级地址设置","kind":{"type":"text"},"default":"app_EMoamEEZ73f0CkXaXp7hrann","advanced":true},{"key":"auth_base","label":"OpenAI Auth 地址","group":"高级地址设置","kind":{"type":"text"},"default":"https://auth.openai.com","advanced":true},{"key":"codex_base","label":"Codex 后端接口地址","group":"高级地址设置","kind":{"type":"text"},"default":"https://chatgpt.com/backend-api/codex","advanced":true},{"key":"client_version","label":"模型目录 client_version","group":"高级地址设置","kind":{"type":"text"},"default":"0.179.0","advanced":true}]},"actions":[{"id":"test_connection","label":"测试连接","description":"使用当前 ChatGPT OAuth 凭据获取可用 Codex 模型列表。","style":"default"}],"status":{"summary":"ChatGPT Codex 已就绪 · 支持设备码与浏览器 PKCE 登录","tone":"ok","items":[{"label":"Codex 后端地址","value":"","tone":"ok","mono":true},{"label":"OAuth 服务地址","value":"","tone":"neutral","mono":true},{"label":"密钥标识","value":"provider-codex/codex","tone":"neutral","mono":true}],"notices":[]}}"#;

/// 生成设置页声明。
pub fn describe(raw_settings: &Value) -> Value {
    let s = Settings::from_value(raw_settings);
    let mut doc: Value = serde_json::from_str(UI_TEMPLATE).unwrap_or(Value::Null);
    if let Some(items) = doc
        .get_mut("status")
        .and_then(|st| st.get_mut("items"))
        .and_then(Value::as_array_mut)
    {
        if let Some(first) = items.first_mut().and_then(Value::as_object_mut) {
            first.insert("value".into(), Value::String(s.codex_base));
        }
        if let Some(second) = items.get_mut(1).and_then(Value::as_object_mut) {
            second.insert("value".into(), Value::String(s.auth_base));
        }
    }
    doc
}
