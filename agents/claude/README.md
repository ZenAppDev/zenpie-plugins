# Claude Code 适配器（`agent-claude`）

这是 ZenPie 官方的 Claude Code 工具适配插件（`slot = "agent"`，`activation = "lazy"`，见 [`plugin.toml`](plugin.toml)），运行在本地 `zenpie-agent` 进程中，用于将 ZenPie 的模型路由、MCP 工具、技能库与规则同步给 Claude Code。

## 同步方式

插件运行在 Wasm 沙箱中，不直接读写磁盘。它根据当前配置文件生成变更计划，由 ZenPie 展示 Diff 预览并自动备份原文件，经你确认后再原子写入。

## 管理的路径与能力

- **可执行探测**：`claude`
- **全局与项目配置**：`~/.claude.json`（`mcpServers.zenpie` 与 `hasCompletedOnboarding: true`，取消同步时保留 `hasCompletedOnboarding`）、`~/.claude/settings.json`、`$WORKSPACE/.mcp.json`、`$WORKSPACE/.claude/**`
- **规则文件**：`~/.claude/CLAUDE.md`、`$WORKSPACE/CLAUDE.md`
- **技能目录**：`~/.claude/skills/**`、`$WORKSPACE/.claude/**`
- **同步内容**：顶层 `model`（避免覆盖 `/model` 切换）、`env.ANTHROPIC_BASE_URL` / `ANTHROPIC_AUTH_TOKEN`、各档位默认模型映射（`ANTHROPIC_DEFAULT_{OPUS,SONNET,HAIKU}_MODEL`、`ANTHROPIC_SMALL_FAST_MODEL`；名字里带档位词的模型归该档位，否则跟随主模型）、`CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC`、顶层 `skipWebFetchPreflight: true`（跳过需直连 `api.anthropic.com` 的 WebFetch 域名安全检查，避免走第三方网关时无法验证域名）、清理旧版写入的 `env.CLAUDE_CODE_AUTO_MODE_SERVER`、插件不写也不改权限模式（`permissions.defaultMode`、`permissions.disableAutoMode`、`skipDangerousModePermissionPrompt` 都由你自己在 Claude Code 里设置），只会把 0.0.9 版整组写进用户级设置的这三项逐项清掉（认 `permissions.disableAutoMode = "disable"` 这个凭据：它在且三项里至少两项原样还在才清；你自己设置的权限项没有这个凭据，包括「`permissions.defaultMode` 设为 `bypassPermissions` + `skipDangerousModePermissionPrompt: true`」这种常见写法，都不动）、主模型的真实上下文窗口与输出上限（`CLAUDE_CODE_MAX_CONTEXT_TOKENS` / `CLAUDE_CODE_MAX_OUTPUT_TOKENS`）、各模型的思考档位（`CLAUDE_CODE_MODEL_CAPABILITIES`）、思考强度（顶层 `effortLevel`；主模型是 Claude 模型时另写 `modelSettings.<模型名>.effortLevel`，`max` 走 `CLAUDE_CODE_EFFORT_LEVEL`）、全量接管冲突清理、HTTP MCP 工具服务、技能目录以及 `CLAUDE.md` 托管规则块（完整实现见 [`src/lib.rs`](src/lib.rs)）。

## `/model` 模型列表

Claude Code 在自定义 `ANTHROPIC_BASE_URL` 下默认只列内置档位，看不到网关里的其他模型。同步时插件把该 Agent 的全部模型写进 `~/.claude/settings.json` 的 `modelPicker`，并以 `replaceBuiltInOptions` 替换内置列表（默认每个档位另留一行，标签形如「模型名 (Opus)」；宿主传 `gateway.picker_tiers_hidden = true` 时只列模型行），这样可以直接在 Claude Code 的 `/model` 里切换网关模型。宿主可先在 `gateway.models` / `gateway.model_details` 里按 Agent 的模型列表勾选结果过滤，插件只列出收到的模型。

每行描述以 `via ZenPie` 结尾，这也是 ZenPie 认领这张列表的凭据：

- 你自己写的 `modelPicker` 不会被覆盖，解绑时也不会被删除；
- 设置了 `ANTHROPIC_CUSTOM_MODEL_OPTION` 时只追加、不替换，保留你自己加的那一行；
- 插件不写 `CLAUDE_CODE_SUBAGENT_MODEL`（子代理跟随会话模型或各自定义里的 `model`），也不整表覆盖或删除 `modelSettings`；旧版本写下的这两类键会在下次同步时逐项清理。
