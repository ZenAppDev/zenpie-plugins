# agent-gemini-cli

为 **Google Gemini CLI**（`gemini`）提供 Plan-Only 配置同步。

## 同步落点

- **全局与项目设置**：`~/.gemini/settings.json` 与 `$WORKSPACE/.gemini/settings.json`（JSONC），写入 `model.name`、`security.auth.selectedType = "gemini-api-key"` 与 `mcpServers.zenpie`（HTTP MCP）；
- **全局与项目规则**：`~/.gemini/GEMINI.md`、`$WORKSPACE/GEMINI.md`（受管 Markdown 区块）；
- **技能目录**：`~/.gemini/skills`、`$WORKSPACE/.gemini/skills`；
- **环境变量接入提示**：启动 `gemini` 前可配置 `GOOGLE_GEMINI_BASE_URL=<ZenPie 网关根地址>` 与 `GEMINI_API_KEY=<ZenPie 专属密钥>`，将推理流量接入 ZenPie 网关。
