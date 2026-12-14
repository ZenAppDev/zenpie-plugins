# agent-kimi-cli

为 **Moonshot Kimi CLI**（`kimi`）提供 Plan-Only 配置同步。

## 同步落点

- **主配置**：`~/.kimi/config.toml`（TOML），写入 `[providers.zenpie]`（`type = "openai_legacy"`、`base_url`、`api_key`）、`[models]` 映射表、`default_model` 及 `[mcp.servers.zenpie]`；
- **规则与技能**：`~/.kimi/AGENTS.md` 与 `~/.kimi/skills`。
