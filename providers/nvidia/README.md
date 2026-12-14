# `provider-nvidia`（NVIDIA NIM）

这是 ZenPie 的模型供应商插件（`slot = "provider"`，`activation = "lazy"`，见 [plugin.toml](plugin.toml)），用于接入 NVIDIA NIM 托管端点（`integrate.api.nvidia.com`）。

## 怎么配置与拿 Key

在 <https://build.nvidia.com/settings/api-keys> 获取 `nvapi-...` 密钥后填入设置页即可。

- 支持接口：`/v1/chat/completions`、`/v1/embeddings` 与 `/v1/models`。
- 说明：NVIDIA NIM 的 `/v1/responses` 仅对极少数模型可用（多数返回 `404`），因此仅声明 `openai` 协议，由网关协议桥负责其余入站协议转换。
