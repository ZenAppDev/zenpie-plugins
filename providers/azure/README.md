# `provider-azure`（Azure OpenAI / Azure AI Foundry）

这是 ZenPie 的模型供应商插件（`slot = "provider"`，`activation = "lazy"`，见 [plugin.toml](plugin.toml)），用于接入用户自建的 Azure OpenAI / Azure AI Foundry 资源。

## 怎么配置与拿 Key

1. 在 Azure Portal（<https://portal.azure.com/#view/Microsoft_Azure_ProjectOxford/CognitiveServicesHub/~/OpenAI>）或 Azure AI Foundry（<https://ai.azure.com>）的 **Keys and Endpoint** 页面复制资源端点与密钥。
2. 在设置页填入 `endpoint`：直接填资源名（如 `my-resource`）、资源地址（如 `https://my-resource.openai.azure.com`、`.cognitiveservices.azure.com`、`.services.ai.azure.com`）或自定义 APIM 网关地址均可，插件会自动归一化为 Azure GA v1 接口（`https://<host>/openai/v1`）。
3. 首次访问私有资源域名前，请在宿主的 `granted_hosts` 列表放行你的资源域名。

## 鉴权与模型发现

- Azure OpenAI API 密钥通过 `api-key` 请求头发送（绝不发送为 `Authorization: Bearer`，该头保留给 Entra ID 令牌）。
- 模型目录优先请求 `/openai/deployments?api-version=2022-12-01` 拉取实际部署名，失败时回退 `/openai/v1/models`；若数据面禁用枚举，可在 `models` 白名单中直接填写部署名称。
- 支持接口：`/v1/chat/completions`、`/v1/responses`、`/v1/embeddings`。
