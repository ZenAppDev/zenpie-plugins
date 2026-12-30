//! `provider-opencode`：OpenCode Go 订阅套餐与 OpenCode Console 按量付费（PAYG / Zen）供应商插件。

pub mod catalog;
pub mod oauth;
pub mod quota;
pub mod routing;
mod ui;
#[cfg(target_arch = "wasm32")]
mod wasm;

#[cfg(test)]
mod tests;

use serde_json::Value;
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::provider::{AuthMethodSpec, ProviderDescriptor};

pub use catalog::{catalog_models, check_api_key, parse_allowlist, seed_models};
pub use oauth::{
    DeviceTokenPoll, OAuthCredential, StoredCredential, build_device_auth_body,
    build_device_token_body, build_refresh_token_body, device_authorization_url, device_token_url,
    interpret_device_auth_start, interpret_device_token_poll, interpret_refresh_response,
    parse_credential, parse_credential_json,
};
pub use quota::{go_quota_view, parse_go_usage};
pub use routing::{
    DEFAULT_USER_AGENT, auth_headers_with_identity, is_allowed_gateway_path, key_outcome,
    resolve_user_agent, session_id_for, upstream_url,
};
pub use ui::describe;

pub const API_HOST: &str = "opencode.ai";
pub const CONSOLE_SERVER: &str = "https://opencode.ai/console";
pub const OAUTH_CLIENT_ID: &str = "opencode-cli";
pub const CONSOLE_URL: &str = "https://opencode.ai/console";
pub const ANTHROPIC_VERSION: &str = zenpie_plugins_kit::provider::DEFAULT_ANTHROPIC_VERSION;
pub const RATE_LIMIT_RETRY_MS: u64 = 5_000;
pub const CHAT_PATH: &str = "/v1/chat/completions";
pub const RESPONSES_PATH: &str = "/v1/responses";
pub const MESSAGES_PATH: &str = "/v1/messages";
pub const COUNT_TOKENS_PATH: &str = "/v1/messages/count_tokens";
pub const EMBEDDINGS_PATH: &str = "/v1/embeddings";
pub const SYSTEMONE_PATH: &str = "/v1/systemone";
pub const PROTOCOLS: [&str; 5] = [
    "openai",
    "openai_responses",
    "anthropic",
    "gemini",
    "systemone",
];

pub const GO_PROVIDER_ID: &str = "opencode-go";
pub const PAYG_PROVIDER_ID: &str = "opencode";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    Go,
    Payg,
}

impl Channel {
    pub const ALL: [Self; 2] = [Self::Go, Self::Payg];

    pub const fn provider_id(self) -> &'static str {
        match self {
            Self::Go => GO_PROVIDER_ID,
            Self::Payg => PAYG_PROVIDER_ID,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Go => "OpenCode Go",
            Self::Payg => "OpenCode Zen (PAYG)",
        }
    }

    pub const fn billing_plan(self) -> &'static str {
        match self {
            Self::Go => "subscription",
            Self::Payg => "payg",
        }
    }

    pub const fn inference_root(self) -> &'static str {
        match self {
            Self::Go => "https://opencode.ai/zen/go",
            Self::Payg => "https://opencode.ai/zen",
        }
    }

    pub fn models_url(self) -> String {
        format!("{}/v1/models", self.inference_root())
    }

    pub fn quota_url(self) -> Option<String> {
        match self {
            Self::Go => Some(format!("{}/v1/usage", self.inference_root())),
            Self::Payg => None,
        }
    }

    pub const fn quota_supported(self) -> bool {
        matches!(self, Self::Go)
    }

    pub fn resolve(provider_id: &str) -> Result<Self, PluginError> {
        match provider_id.trim() {
            GO_PROVIDER_ID | "go" => Ok(Self::Go),
            PAYG_PROVIDER_ID | "zen" | "opencode-zen" | "payg" => Ok(Self::Payg),
            other => Err(PluginError::invalid_input(format!(
                "未知的 OpenCode 供应商 `{other}`（可用：`{GO_PROVIDER_ID}` 或 `{PAYG_PROVIDER_ID}`）"
            ))),
        }
    }

    pub fn descriptor(self) -> Value {
        let mut d = ProviderDescriptor::new(
            self.provider_id(),
            self.label(),
            "openai",
            &PROTOCOLS,
            &["api_key", "device_code"],
            self.quota_supported(),
        )
        .brand_label("OpenCode")
        .short_label(if self == Self::Go {
            "OpenCode Go"
        } else {
            "OpenCode"
        })
        .default_base_url(self.inference_root())
        .key_prefixes(&["oc_sk_"])
        .console_url(CONSOLE_URL)
        .plan(
            self.billing_plan(),
            match self {
                Self::Go => "OpenCode Go 订阅",
                Self::Payg => "按量付费（PAYG）",
            },
        )
        .auth_methods(&[
            AuthMethodSpec::device_code("OpenCode 账号设备码登录"),
            AuthMethodSpec::api_key(),
        ]);
        if self == Self::Payg {
            d = d.quota_exhausted_markers(&[
                "Insufficient account funds",
                "insufficient account funds",
            ]);
        }
        d.into_value()
    }
}

fn list_providers(_: Value) -> Option<Value> {
    result(Ok(Value::Array(
        Channel::ALL.into_iter().map(Channel::descriptor).collect(),
    )))
}

zenpie_plugins_kit::export_provider_plugin!(
    list_providers: list_providers,
    authorize: wasm::authorize,
    finish: wasm::finish,
    refresh: wasm::refresh,
    models: wasm::models,
    call: wasm::call,
    quota: wasm::quota,
    ui_describe: wasm::ui_describe,
    ui_invoke_action: wasm::ui_invoke_action,
);
