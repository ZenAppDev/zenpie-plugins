# OpenAI (`provider-openai`)

这是 ZenPie 的模型供应商插件（`slot = "provider"`，`activation = "lazy"`，见 [plugin.toml](plugin.toml)）。它只连接 OpenAI 官方服务（`api.openai.com`）。

## 怎么拿 Key

在 [OpenAI API Keys](https://platform.openai.com/api-keys) 创建 API Key（通常以 `sk-` 或 `sk-proj-` 开头），加进 OpenAI 的 KeyPool 就能用。Key 不能为空，也不能带空白或控制字符。

设置里还可以按需填写 `organization`、`project` 和模型白名单 `models`。填了 `organization` 或 `project` 后，如果客户端自己没有传 `openai-organization` / `openai-project` 请求头，插件会自动补上（拉取模型列表时也会带上）；客户端自己传了则以客户端为准。

## 用量信息

OpenAI 不通过 API 提供账户余额查询，插件会返回 `unsupported`。要看用量和账单请前往 OpenAI 控制台。

## 限制与原因

- 只放行 OpenAI 官方白名单内的对话、Responses、向量、生图和视频端点，未知路径、查询串和路径穿越会被直接拒绝。
- 网关路径和上游地址的对应关系、模型目录的过滤与能力推断都定义在 [src/lib.rs](src/lib.rs)。
