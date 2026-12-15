# 生图与生视频工具（`tools-media-gen`）

通过 `Slot::Tools` 导出 `generate_image`、`generate_video`、`generation_result` 三个标准 MCP 工具，经由总线（`bus-invoke`）复用已配置供应商插件的密钥池与路由，不重复保存密钥，也不直连任何外部厂商域名。

## 核心特点

- **协议优先的多模态回退**：优先依据模型的 `output_modalities`、`protocols` 与 `preferred_api` 判定是否支持多模态生图；当供应商不支持 `/v1/images/*` 时自动回退至 Gemini `:generateContent` 或 OpenAI 多模态 `/v1/chat/completions`。
- **零大图深拷贝**：拆解供应商返回的 Base64 图像载荷时按值移动 `body`，多模态响应仅归一化一次，避免多 MiB 重复内存分配。
- **20 秒混合轮询与无状态恢复**：异步生图/生视频任务最多等待 20 秒，超时后返回 `vid_` / `img_` 任务 ID 供 `generation_result` 继续轮询，并按调用方 API Key 做归属隔离。

## 清单与权限（`plugin.toml`）

- 插件 ID：`tools-media-gen`（版本 `0.0.6`，要求宿主 `>= 0.0.6`）
- 槽位：`tools`（多例模块 `default`）
- 最小权限：`use_slots = ["provider"]`、`storage = true`（零直连外网域名）
- 超时限制：`call_timeout_ms = 60000`
