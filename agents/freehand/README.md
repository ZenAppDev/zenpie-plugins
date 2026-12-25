# Freehand 适配器（`agent-freehand`）

ZenPie 官方的 Microsoft Freehand 适配插件（`slot = "agent"`，`activation = "lazy"`，见 [`plugin.toml`](plugin.toml)），运行在本地 `zenpie-agent` 进程中，通过 Plan-Only 模式将 ZenPie 模型目录、密钥、MCP 工具、技能库与规则同步至 Freehand。

## 管理的路径与能力

- **可执行探测**：`freehand`，以及 Freehand Desktop 在 Windows、macOS、Linux 上的默认安装路径（`probe_paths`）
- **配置文件**：`~/.freehand/config.json`（`openai-responses` 顶层配置、`connections.zenpie`、`active_connection`、`model_options`、`mcp_servers.zenpie`）与 `~/.freehand/auth.json`（`api_keys.ZENPIE_FREEHAND_API_KEY`）
- **规则文件**：`~/.freehand/AGENTS.md`、`$WORKSPACE/AGENTS.md`
- **技能目录**：`~/.freehand/skills/**`、`$WORKSPACE/.freehand/skills/**`
- **实现**：[`src/lib.rs`](src/lib.rs)
