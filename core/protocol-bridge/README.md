# Protocol Bridge (`protocol-bridge`)

ZenPie 官方 M×N 模型协议转换独占插件（`slot = "protocol"`，`abi_version = "1.1"`，纯 Rust `wasm32-unknown-unknown`，零网络权限 `http_allow_hosts = []`）。

## 支持协议矩阵（4 × 4 = 12 条跨协议路径）

- `openai_chat`（`POST /v1/chat/completions`）
- `openai_responses`（`POST /v1/responses`）
- `anthropic`（`POST /v1/messages`）
- `gemini`（`POST /v1beta/models/{model}:generateContent` / `:streamGenerateContent?alt=sse`）

## 核心特性

- 内部星型架构：`M → Canonical IR → N`，支持文本、系统指令、多轮对话、图片多模态、Tool Definition / Call / Result、Thinking / Reasoning、Structured Output、Usage 与 Finish Reason；
- 通过 `protocol.capabilities` 返回动态 `endpoints` 描述表（路由匹配规则、流式后缀、错误风格与工具兼容策略），并在同/跨协议下统一处理推理强度注入、Token 上限钳制、400 拒收强度解析及多轮仿真搜索（`ws-*`）编解码；
- 增量流式 SSE 状态机：经宿主 `early-return` 与 `BodyHandle` 管道逐事件实时转换，零全量缓冲；
- `best_effort`（保留主语义并输出结构化 `warnings`）与 `strict`（遇到不可无损表达字段返回 `invalid-input` / HTTP `400`）双降级策略；
- 最终非 2xx 上游错误体规范化映射为入站协议标准错误结构；
- 提供 `zenpie-decl 1.1` `StatusView`，在界面展示 4×4 协议矩阵、ABI `1.1` 及零网络权限状态。
