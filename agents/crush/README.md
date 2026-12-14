# agent-crush

为 **Charm Crush** 提供 Plan-Only 配置同步。

## 同步落点

- **全局与项目配置**：`~/.config/crush/crush.json` 与 `$WORKSPACE/.crush.json`（JSONC），写入 `providers.zenpie`（`type = "openai-compat"`、`base_url`、`api_key`、`models`）、`models.large`/`models.small` 及 `mcp.zenpie`（`type = "http"`）；
- **规则与技能**：`~/.config/crush/CRUSH.md`、`$WORKSPACE/CRUSH.md` 与 `~/.config/crush/skills`。
