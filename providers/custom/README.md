# 自定义模型接口（`provider-custom`）

这是 ZenPie 的模型供应商插件（`slot = "provider"`，`version = "0.0.5"`，`activation = "lazy"`，见 [plugin.toml](plugin.toml)）。它用来连接你自己指定的第三方中转站或局域网自建模型服务，并声明了 `replaces = ["provider-std"]` 接管原 `provider-std` 的自定义接口能力。

## 怎么配置与拿 Key

这个插件默认不预置任何官方供应商（空配置时不会列出 OpenAI、Anthropic 或 Gemini；官方直连请分别安装 `provider-openai`、`provider-anthropic`、`provider-gemini`）。

在插件设置里填写服务地址 `api_base`（或通过 `instances` 添加多个自定义实例）并选择协议模式（`openai`、`openai_responses`、`anthropic`、`gemini`）。需要鉴权的服务把 API Key 加进对应实例的 KeyPool 即可；局域网免密服务（如自建 vLLM、Ollama、LM Studio、llama.cpp、GPUStack、MLX-Serve 或 oMLX）可以不填 Key，或将 `auth_mode` 设为 `none`。设置页内置 `list_presets` 快捷模板，覆盖 `lmstudio`、`llamacpp`、`gpustack`、`mlx-serve`、`omlx`、`vllm-lan`、`ollama-lan`、`new-api` 与 `litellm`（其中 `new-api` 与 `litellm` 默认同时启用 `openai`、`openai_responses`、`anthropic`、`gemini` 四种协议）。

插件不预放行任何外网域名（`http_allow_hosts = []`）。填写自定义地址前，需要先在宿主的允许主机列表（`granted_hosts`）里放行对应域名、本机回环地址（如 `localhost`、`127.0.0.1`）或局域网 IP。

## 用量信息

各家第三方中转和本地服务的计费方式不同，插件不提供统一的用量查询，会返回 `unsupported`。

## 限制与原因

- 为了支持本机与局域网内的 vLLM、Ollama、LM Studio、LiteLLM 等服务，清单声明了 `allow_private_network = true`，安装或更新时 ZenPie 会要求你明确确认。
- 出于安全原因，宿主始终拦截云元数据（`169.254.0.0/16`）、链路本地（`fe80::/10`）、多播与 `0.0.0.0` / `::` 等危险地址。
- 当 `api_base` 已经以 `/v1` 结尾时，拼接 `/v1/...` 路径会自动去重，不会拼出 `/v1/v1/...`；转发 Gemini 原生路径（`/v1beta/models/...`）时也会自动剥离尾部 `/v1` 并默认注入 `x-goog-api-key`；上游不支持 `/models`（返回 `404` 或 `405`）时模型列表会回退为空数组。
- 配置字段、鉴权模式、预设示例模板与路径拼接规则定义在 [src/config.rs](src/config.rs) 和 [src/routing.rs](src/routing.rs)。
