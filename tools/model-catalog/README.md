# tools-model-catalog

基于纯 Rust Core Wasm 的模型目录与能力元数据插件（`Slot::Tools` 多例槽位），负责从 `https://models.dev/api.json` 流式拉取开放模型元数据，并结合内置离线模型家族矩阵为各供应商发现的模型补齐上下文/输出上限、输入输出模态、价格、发布日期、推理档位阶梯与能力分类标签。

## 核心能力

- **流式零 DOM 解析（防 OOM）**：通过宿主 `http-send` 与分块 `body-read-chunk` 边读边解析 `models.dev/api.json`，跳过无关字段并仅持久化紧凑索引，避免整树 DOM 膨胀。
- **条件请求与 TTL 缓存**：支持 `ETag`（`If-None-Match` / `304 Not Modified`）与可配置 Fresh TTL（默认 6 小时）及强制刷新最小防抖间隔（5 分钟），拉取失败时保留旧目录平滑降级。
- **厂商与聚合器键映射**：支持跨厂商别名解析（如 `anthropic`/`claude`、`z-ai`/`glm`/`zhipuai`、`moonshot`/`kimi`、`alibaba`/`qwen`、`github-copilot` 等）、版本号分隔符互换（`4.7` ↔ `4-7`）、日期与渠道标签剥离、以及无版本同族继承。
- **完整推理与能力矩阵**：涵盖各主流模型家族的离线推理档位阶梯，并自动计算 `supports_reasoning`、`supports_vision`、`supports_image_gen`、`supports_video_gen`、`supports_web_search`、`dated_snapshot` 与 `recommended` 分类标签。
- **零 `/mcp` 工具污染**：`discover-tools` 固定返回空数组 `{"tools": []}`，所有元数据同步与富化均通过 `ui-decl#invoke-action` 提供给宿主与界面。

## 动作协议（`ui-decl#invoke-action`）

- `model-catalog-info`：返回 `{"capability": "model-catalog", "label": "...", "source": "models.dev"}` 供宿主动态发现。
- `model-catalog-refresh`：按 TTL 或 `force: true` 流式刷新 `models.dev/api.json` 并持久化紧凑索引。
- `model-catalog-enrich`：按批次富化供应商模型列表（`requests: [{"plugin_id", "provider_id", "default_protocols", "models"}]`）。
- `model-catalog-status`：查询当前缓存的模型与供应商数量、上次拉取时间、ETag 及源状态。

## 权限声明（最小权限）

- `http_allow_hosts = ["models.dev"]`：仅允许访问 `https://models.dev/api.json`。
- `storage = true`：用于持久化紧凑模型目录索引与刷新元数据。
- 无私钥、无本地文件系统访问、无子进程派生权限。
