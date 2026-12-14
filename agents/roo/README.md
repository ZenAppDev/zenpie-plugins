# agent-roo

为 **Roo Code** 提供 Plan-Only 配置同步。

## 同步落点

- **模型路由**：`~/.roo/settings.json`（JSONC），写入 `apiProvider = "openai"`、`openAiBaseUrl`、`openAiApiKey` 与 `openAiModelId`；
- **MCP 聚合网关**：`~/.roo/mcp.json` 与 `$WORKSPACE/.roo/mcp.json`（JSONC），写入 `mcpServers.zenpie`；
- **规则与技能**：`~/.roo/rules/zenpie.md`、`$WORKSPACE/.roo/rules/zenpie.md` 与 `~/.roo/skills`、`$WORKSPACE/.roo/skills`。
