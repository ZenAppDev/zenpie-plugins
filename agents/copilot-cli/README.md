# agent-copilot-cli

为 **GitHub Copilot CLI** 提供 Plan-Only 配置同步。

## 同步落点

- **主配置**：`~/.copilot/config.json`（JSONC），写入 `model` 与 `custom_provider`（指向 ZenPie `/v1`）；
- **MCP 聚合网关**：`~/.copilot/mcp-config.json`（JSONC），写入 `mcpServers.zenpie`；
- **规则与技能**：`~/.copilot/copilot-instructions.md`、`$WORKSPACE/.github/copilot-instructions.md` 与 `~/.copilot/skills`。
