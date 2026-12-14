# 模型目录与能力元数据（`tools-model-catalog`）

通过零 DOM 流式反序列化同步 `models.dev` 目录，为各供应商插件返回的模型列表补齐上下文/输出上限、多模态能力、定价、发布日期、思考档位矩阵与**严格最新代推荐标记（`recommended`）**。

## 核心特点

- **零 DOM 流式拉取与解码**：网络拉取走 `http-send` + 分块 `body-read-chunk` 流式解析，本地索引加载同样使用零 DOM 流式反序列化，并在 Wasm 实例内存（`thread_local!`）中缓存预建的 O(1) 倒排索引（`IndexedCatalog`）。
- **严格最新代推荐（`recommended`）**：在每个供应商批次内按模型家族（Claude、GPT、o 系列、Gemini、DeepSeek、GLM、Kimi、MiniMax、Qwen、Grok、Doubao Seed 及通用版本号家族）自动筛选最新代规范正式模型；明确过时的老一代、带日期快照（`-YYYYMMDD` / `-YYYY-MM-DD` / `-YYMMDD` / `-MM-DD` / `-MMDD`）以及已被正式版替代的预览/实验变体一律不推荐。
- **厂商映射与聚合器判定**：复用 `kit::catalog` 单一真相源的离线推理矩阵；聚合器判定优先读取请求显式传入的 `is_aggregator`，缺省时再回退到 `src/keys.rs` 的厂商目录映射。
- **不污染 AI 工具列表**：`tools#discover-tools` 返回空列表，全部能力通过 `ui-decl#invoke-action`（`model-catalog-info` / `model-catalog-refresh` / `model-catalog-enrich` / `model-catalog-status`）提供。

## 清单与权限（`plugin.toml`）

- 插件 ID：`tools-model-catalog`（版本 `0.0.3`，要求宿主 `>= 0.0.6`）
- 槽位：`tools`（多例模块 `default`）
- 最小权限：`http_allow_hosts = ["models.dev"]`、`storage = true`
- 资源限制：`call_timeout_ms = 60000`、`max_memory_mb = 128`
