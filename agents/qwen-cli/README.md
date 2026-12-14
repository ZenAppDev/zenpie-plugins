# agent-qwen-cli

为 **Qwen Code CLI**（`qwen`）提供 Plan-Only 配置同步。

## 同步落点

- **全局与项目设置**：`~/.qwen/settings.json` 与 `$WORKSPACE/.qwen/settings.json`（JSONC），写入 `modelProviders.openai`（指向 ZenPie `/v1` 与模型清单）、`model.name`、`security.auth.selectedType = "openai"` 及 `mcpServers.zenpie`；
- **规则与技能**：`~/.qwen/QWEN.md`、`$WORKSPACE/QWEN.md` 与 `~/.qwen/skills`。
