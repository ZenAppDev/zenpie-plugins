# agent-trae

为 **Trae IDE** 提供 Plan-Only 配置同步。

## 同步落点

- **MCP 聚合网关**：`~/.trae/mcp.json` 与 `$WORKSPACE/.trae/mcp.json`（JSONC），写入 `mcpServers.zenpie`；
- **规则与技能**：`~/.trae/rules/zenpie.md`、`$WORKSPACE/.trae/rules/zenpie.md` 与 `~/.trae/skills`、`$WORKSPACE/.trae/skills`；
- **自定义模型提示**：可在 Trae 模型设置中添加自定义 OpenAI 兼容端点，填入 ZenPie 网关 `/v1` 与专属密钥。
