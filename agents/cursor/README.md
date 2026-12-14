# agent-cursor

为 **Cursor IDE** 提供 Plan-Only 配置同步。

## 同步落点

- **MCP 聚合网关**：`~/.cursor/mcp.json` 与 `$WORKSPACE/.cursor/mcp.json`（JSONC），写入 `mcpServers.zenpie`；
- **规则文件**：`~/.cursor/rules/zenpie.mdc` 与 `$WORKSPACE/.cursor/rules/zenpie.mdc`（受管 Markdown 区块）；
- **技能目录**：`~/.cursor/skills` 与 `$WORKSPACE/.cursor/skills`；
- **模型接入提示**：可在 Cursor 设置 `Models -> Override OpenAI Base URL` 填入 ZenPie 网关 `/v1` 与专属密钥。
