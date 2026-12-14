# Codex CLI 适配器（`agent-codex`）

这是 ZenPie 官方的 OpenAI Codex CLI 工具适配插件（`slot = "agent"`，`activation = "lazy"`，见 [`plugin.toml`](plugin.toml)），运行在本地 `zenpie-agent` 进程中，用于将 ZenPie 的模型路由、MCP 工具、技能库与规则同步给 Codex CLI。

## 同步方式

插件运行在 Wasm 沙箱中，不直接读写磁盘。它生成 Plan-Only TOML / Markdown 变更计划，由 ZenPie 展示 Diff 预览并自动备份原文件，确认后再写入，同时支持一键取消同步并还原受管键。

## 管理的路径与能力

- **可执行探测**：`codex`
- **配置文件（TOML）**：`~/.codex/config.toml`、`$WORKSPACE/.codex/**`
- **规则文件**：`~/.codex/AGENTS.md`、`$WORKSPACE/AGENTS.md`
- **技能目录**：`~/.codex/skills/**`、`$WORKSPACE/.codex/**`
- **同步内容**：顶层 `model_provider = "zenpie"`、`model`、`model_reasoning_effort`，`[model_providers.zenpie]`（`wire_api = "responses"` + `experimental_bearer_token`，保留用户原有的其它 `[model_providers.*]` 表）、`[mcp_servers.zenpie]`、技能库以及 `AGENTS.md` 托管规则块（完整实现见 [`src/lib.rs`](src/lib.rs)）。
