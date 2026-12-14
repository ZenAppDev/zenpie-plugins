# agent-aider

为 **Aider** 提供 Plan-Only 配置同步。

## 同步落点

- **全局与项目配置**：`~/.aider.conf.yml` 与 `$WORKSPACE/.aider.conf.yml`（YAML），写入 `openai-api-base`（指向 ZenPie `/v1`）、`openai-api-key`、`model: "openai/<默认模型>"` 及 `show-model-warnings: false`；
- **项目规则**：`$WORKSPACE/CONVENTIONS.md`（受管 Markdown 区块）。
