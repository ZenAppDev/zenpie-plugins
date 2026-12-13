# Google Gemini (`provider-gemini`)

这是 ZenPie 的模型供应商插件（`slot = "provider"`，`activation = "lazy"`，见 [plugin.toml](plugin.toml)）。它只连接 Google Gemini 官方服务（`generativelanguage.googleapis.com`）。

## 怎么拿 Key

在 [Google AI Studio](https://aistudio.google.com/apikey) 创建 API Key（通常以 `AIza` 开头），加进 Google Gemini 的 KeyPool 就能用。Key 不能为空，也不能带空白或控制字符。

设置里可选填模型白名单 `models`，留空表示展示上游返回的全部模型。

## 用量信息

Google Gemini 官方不提供余额或配额查询接口，插件会返回 `unsupported`。用量与限额请前往 Google AI Studio 查看。

## 限制与原因

- 同时接受 Gemini 原生请求（使用 `x-goog-api-key` 鉴权，并保留 `x-goog-api-client` 等客户端头）和 OpenAI 兼容请求（自动映射到 `/v1beta/openai/...` 并改用 `Bearer` 鉴权）。
- 网关规范媒体请求（生图与视频）会自动转换成 Gemini 对应的 Imagen / Nano Banana / Veo 上游格式；视频 `{id}` 支持 URL 编码的 Veo 异步操作名。
- 只允许访问官方域名 `generativelanguage.googleapis.com`；如果要接第三方中转，请改用 `provider-custom`。
- 网关路径、媒体转换和模型目录解析都定义在 [src/lib.rs](src/lib.rs)。
