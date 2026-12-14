# agent-cline

为 **Cline** 提供 Plan-Only 配置同步。

## 同步落点

- **模型提供商**：`~/.cline/data/settings/providers.json`（JSONC），写入 `providers.zenpie`（指向 ZenPie `/v1` 与模型清单）与默认路由；
- **MCP 聚合网关**：`~/.cline/data/settings/cline_mcp_settings.json`（JSONC），写入 `mcpServers.zenpie`；
- **规则与技能**：`~/.cline/rules/zenpie.md`、`$WORKSPACE/.clinerules/zenpie.md` 与 `~/.cline/skills`。
