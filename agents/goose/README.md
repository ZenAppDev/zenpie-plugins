# agent-goose

为 **Block Goose** 提供 Plan-Only 配置同步。

## 同步落点

- **自定义供应商**：`~/.config/goose/custom_providers/zenpie.json`（JSONC），写入 `engine = "openai"`、`base_url`（指向 `/v1`）、`dynamic_models = true`、`models` 与 `headers.Authorization`；
- **主配置与 MCP 扩展**：`~/.config/goose/config.yaml`（YAML），写入 `GOOSE_PROVIDER = "zenpie"`、`GOOSE_MODEL` 与 `extensions.zenpie`（`streamable_http` 指向 `/mcp`）；
- **规则与技能**：`~/.config/goose/AGENTS.md`、`$WORKSPACE/.goosehints` 与 `~/.config/goose/skills`。
