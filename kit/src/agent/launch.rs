//! Agent 声明式启动包装元数据（供宿主 Shell 自动接管与 `zenpie agent run|env` 使用）。
//!
//! 插件只声明静态启动元数据（环境变量模板、前置参数、模型配置路径、模型参数旗标与透传参数），
//! 绝不提供可执行 Shell 代码；宿主在核验 `capabilities.shell_wrapper = true` 与路径白名单后，
//! 按固定模板安装受管 Shell 包装并在启动时按需注入配置与密钥。

use serde_json::{Map, Value, json};

/// Agent 声明式启动规格（序列化至 `list-agents` 的 `launch` 字段）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LaunchSpec {
    /// 启动时注入的环境变量键值对（值支持 `{url}` / `{v1}` / `{key}` / `{config}` 占位符）。
    pub env: &'static [(&'static str, &'static str)],
    /// 插入到用户参数之前的前置 CLI 参数（值支持 `{url}` / `{v1}` / `{key}` / `{config}` 占位符）。
    pub args: &'static [&'static str],
    /// 受管模型配置文件虚拟路径（须落在 `capabilities.agent_paths` 内）。
    pub config_path: Option<&'static str>,
    /// 从 `config_path` JSON 中读取当前默认模型的点分键路径（如 `"model"`）。
    pub model_field: Option<&'static str>,
    /// 传给 Agent CLI 指定模型的参数旗标（如 `"--model"`）。
    pub model_flag: Option<&'static str>,
    /// 命中任意项时跳过 ZenPie 注入、透传原始命令的参数集合（如 `remote-control`）。
    pub plain_args: &'static [&'static str],
}

impl LaunchSpec {
    /// 转为规范 JSON 对象（省略值为 `None` 的可选字段）。
    pub fn to_json(&self) -> Value {
        let mut env_map = Map::with_capacity(self.env.len());
        for (k, v) in self.env {
            env_map.insert((*k).to_string(), Value::String((*v).to_string()));
        }
        let mut obj = Map::new();
        obj.insert("env".to_string(), Value::Object(env_map));
        obj.insert("args".to_string(), json!(self.args));
        if let Some(config_path) = self.config_path {
            obj.insert("config_path".to_string(), json!(config_path));
        }
        if let Some(model_field) = self.model_field {
            obj.insert("model_field".to_string(), json!(model_field));
        }
        if let Some(model_flag) = self.model_flag {
            obj.insert("model_flag".to_string(), json!(model_flag));
        }
        obj.insert("plain_args".to_string(), json!(self.plain_args));
        Value::Object(obj)
    }
}
