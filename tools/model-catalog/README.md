# 模型目录与能力元数据（`tools-model-catalog`）

通过零 DOM 流式反序列化同步 `models.dev` 目录，为各供应商插件返回的模型列表补齐上下文/输出上限、多模态能力、定价、发布日期、思考档位矩阵（含同家族新版本启发式继承）与**严格最新代推荐标记（`recommended`）**。

## 核心特点

- **零 DOM 流式拉取与智能 ETag 刷新**：网络拉取走 `http-send` + 分块 `body-read-chunk` 流式解析，默认 Fresh TTL 为 **1 小时**（3600 秒）并带 **5 分钟**最小冷却防抖（`FORCE_MIN_INTERVAL_SECS`）。命中 `304 Not Modified` 时刷新 `fetched_at` 与 `etag` 并返回 `refreshed: false`（零重建成本）；`200 OK` 更新本地紧凑索引后返回 `refreshed: true` 触发宿主重新富化；同时保留 Wasm 线程本地 `IndexedCatalog` O(1) 倒排索引缓存。
- **同家族模型启发式与未命中信号**：
  - 当供应商率先上线新小版本或新变体（如 `deepseek/deepseek-v4.1-flash`、`claude-sonnet-4-7`、`gpt-5.5`）而 `models.dev` 尚未收录时，按「精确目录条目 → 同主版本目录兄弟 → 离线家族矩阵 → 跨主版本目录兄弟 → 同批次供应商兄弟」顺序向前继承 `reasoning_efforts`、`default_reasoning_effort` 与保守 `limit`/能力字段（跨版本兄弟不继承定价与发布日期；同版本日期快照或 `-fast`/`-priority` 别名回退同版本定价，并保留 `cache_write_1h` 与 `over_200k` 阶梯定价及供应商上报 `cost` 覆盖）。
  - 严格隔离厂商命名空间，并对向量、重排、语音、OCR、审核、纯生图/生视频及旧代非推理模型（如 `gpt-3*`、`gpt-4o`、`claude-3-5`、`deepseek-coder`、`deepseek-v2`）实行零假阳性护栏。
  - `model-catalog-enrich` 顶层额外返回 `has_catalog_misses` 布尔信号，当批次内存在未精确命中 `models.dev` 的有效对话模型时提醒宿主执行受冷却保护的条件刷新。
- **严格最新代推荐（`recommended`）**：在每个供应商批次内按模型家族（Claude、GPT、o 系列、Gemini、DeepSeek、GLM、Kimi、MiniMax、Qwen、Grok、Doubao Seed 及通用版本号家族）自动筛选最新代规范正式模型；明确过时的老一代、带日期快照（`-YYYYMMDD` / `-YYYY-MM-DD` / `-YYMMDD` / `-MM-DD` / `-MMDD`）以及已被正式版替代的预览/实验变体一律不推荐。
- **厂商映射与聚合器判定**：复用 `kit::catalog` 并扩展前向兼容家族规则；聚合器判定优先读取请求显式传入的 `is_aggregator`，缺省时再回退到 `src/keys.rs` 的厂商目录映射。
- **目录展示名（`capabilities.catalog_name`）**：保存 `models.dev` 的 `name`，富化时按「原厂目录 → 当前供应商目录 → 全目录多数拼法」写入 `capabilities.catalog_name`（如 `k3` → `Kimi K3`），去掉聚合目录的「厂商: 」前缀；只允许同一型号点号与连字符互换，不从兄弟型号继承。查不到时清空旧值。旧版索引没有名称，升级后下次刷新不带旧 ETag，强制重新拉取。
- **不污染 AI 工具列表**：`tools#discover-tools` 返回空列表，全部能力通过 `ui-decl#invoke-action`（`model-catalog-info` / `model-catalog-refresh` / `model-catalog-enrich` / `model-catalog-status` / `model-catalog-pricing`）提供。其中 `model-catalog-pricing` 接收 `provider_id` 与 `model_ids`（单次最多 64 个），按厂商目录与模型前缀规则批量返回 `prices` 映射中的刊例单价（美元 / 百万 Token，含缓存与长上下文档位），供网关在未命中本地模型表时做实时计价兜底。

## 清单与权限（`plugin.toml`）

- 插件 ID：`tools-model-catalog`（版本 `0.0.8`，要求宿主 `>= 0.0.6`）
- 槽位：`tools`（多例模块 `default`）
- 最小权限：`http_allow_hosts = ["models.dev"]`、`storage = true`
- 资源限制：`call_timeout_ms = 60000`、`max_memory_mb = 128`
