# Claude Code 适配器（`agent-claude`）

这是 ZenPie 官方的 Claude Code 工具适配插件（`slot = "agent"`，`activation = "lazy"`，见 [`plugin.toml`](plugin.toml)），运行在本地 `zenpie-agent` 进程中，用于将 ZenPie 的模型路由、MCP 工具、技能库与规则同步给 Claude Code。

## 同步方式

插件运行在 Wasm 沙箱中，不直接读写磁盘。它根据当前配置文件生成变更计划，由 ZenPie 展示 Diff 预览并自动备份原文件，经你确认后再原子写入。

## 管理的路径与能力

- **可执行探测**：`claude`
- **全局与项目配置**：`~/.claude.json`（`mcpServers.zenpie` 与 `hasCompletedOnboarding: true`，取消同步时保留 `hasCompletedOnboarding`）、`~/.claude/settings.json`、`$WORKSPACE/.mcp.json`、`$WORKSPACE/.claude/**`
- **规则文件**：`~/.claude/CLAUDE.md`、`$WORKSPACE/CLAUDE.md`
- **技能目录**：`~/.claude/skills/**`、`$WORKSPACE/.claude/**`
- **同步内容**：顶层 `model`（避免覆盖 `/model` 切换）、`env.ANTHROPIC_BASE_URL` / `ANTHROPIC_AUTH_TOKEN`、各档位默认与子代理模型映射（`ANTHROPIC_DEFAULT_{OPUS,SONNET,HAIKU}_MODEL`、`ANTHROPIC_SMALL_FAST_MODEL`、`CLAUDE_CODE_SUBAGENT_MODEL`）、`CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC`、思考强度（含 `modelSettings.<model>.effortLevel`）、全量接管冲突清理、HTTP MCP 工具服务、技能目录以及 `CLAUDE.md` 托管规则块（完整实现见 [`src/lib.rs`](src/lib.rs)）。
