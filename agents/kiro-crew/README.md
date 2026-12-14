# agent-kiro-crew

为 **Kiro CLI / Kiro Crew** 提供 Plan-Only 配置同步。

## 同步落点

- **Kiro Crew 配置**：`~/.kiro-crew/config.json`（JSONC），写入 `agent.acp_backend`、`agent.member_acp_backend` 与 `zenpie` 网关地址/模型列表；
- **MCP 聚合网关**：`~/.kiro/settings/mcp.json` 与 `$WORKSPACE/.kiro/settings/mcp.json`（JSONC），写入 `mcpServers.zenpie`；
- **Steering 规则与技能**：`~/.kiro/steering/zenpie.md`、`$WORKSPACE/.kiro/steering/zenpie.md` 与 `~/.kiro/skills`。
