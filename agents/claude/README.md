# Claude Code 适配器（`agent-claude`）

这是 ZenPie 官方的 Claude Code 工具适配插件（`slot = "agent"`，`activation = "lazy"`，见 [`plugin.toml`](plugin.toml)），运行在本地 `zenpie-agent` 进程中，用于将 ZenPie 的模型路由、MCP 工具、技能库与规则同步给 Claude Code。

## 同步方式

插件运行在 Wasm 沙箱中，不直接读写磁盘。它根据当前配置文件生成变更计划，由 ZenPie 展示 Diff 预览并自动备份原文件，经你确认后再原子写入。

## 管理的路径与能力

- **可执行探测**：`claude`
- **全局与项目配置**：`~/.claude.json`（`mcpServers.zenpie` 与 `hasCompletedOnboarding: true`，取消同步时保留 `hasCompletedOnboarding`）、`~/.claude/settings.json`、`$WORKSPACE/.mcp.json`、`$WORKSPACE/.claude/**`
- **规则文件**：`~/.claude/CLAUDE.md`、`$WORKSPACE/CLAUDE.md`
- **技能目录**：`~/.claude/skills/**`、`$WORKSPACE/.claude/**`
- **同步内容**：顶层 `model`（同步时若 `settings.json` 里已有网关提供的模型 ID（含带供应商前缀的写法）或已显式指定档位模型的档位名，则保留你在 Claude Code `/model` 选的模型，不会每次同步改回默认模型；模型已不可用或缺失时才写入默认模型）、`env.ANTHROPIC_BASE_URL` / `ANTHROPIC_AUTH_TOKEN`、各档位与子代理模型（宿主经 `gateway.tier_models` 传入 `opus` / `sonnet` / `haiku` / `subagent` 的单选模型；未指定任何档位时不写 `ANTHROPIC_DEFAULT_*_MODEL` 与 `ANTHROPIC_SMALL_FAST_MODEL` 并清掉旧值，让新会话跟随 `model`、恢复会话保留该会话保存的模型；显式指定档位后写入 `ANTHROPIC_DEFAULT_{OPUS,SONNET,HAIKU}_MODEL`，未指定的档位跟随主模型；指定了子代理模型时写入 `CLAUDE_CODE_SUBAGENT_MODEL`）、`CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC`、顶层 `skipWebFetchPreflight: true`（跳过需直连 `api.anthropic.com` 的 WebFetch 域名安全检查，避免走第三方网关时无法验证域名）、清理旧版写入的 `env.CLAUDE_CODE_AUTO_MODE_SERVER` 与 `env.ANTHROPIC_MODEL`、YOLO 免确认模式（宿主经 `gateway.yolo_mode` 控制，缺省开启：开启时在用户级设置写入 `permissions.defaultMode = "bypassPermissions"`、`permissions.disableAutoMode = "disable"` 与 `skipDangerousModePermissionPrompt: true`；关闭、解绑或关闭「同步模型配置」时逐项清掉 0.0.9 版或当前版本写下的整组，认 `permissions.disableAutoMode = "disable"` 这个凭据，你自己单独设置的权限项没有这个凭据就不动）、主模型的真实上下文窗口与输出上限（`CLAUDE_CODE_MAX_CONTEXT_TOKENS` / `CLAUDE_CODE_MAX_OUTPUT_TOKENS`）、各模型的思考档位（`CLAUDE_CODE_MODEL_CAPABILITIES`）、思考强度（顶层 `effortLevel`；主模型是 Claude 模型时另写 `modelSettings.<模型名>.effortLevel`，`max` 走 `CLAUDE_CODE_EFFORT_LEVEL`）、Git 提交署名（宿主经 `gateway.commit_attribution` 传入完整的 `attribution` JSON 对象（例如关闭提交、PR 与 Session 链接署名的对象，或自定义提交署名并关闭 PR 署名与 Session 链接的对象），插件原样写入 `attribution` 键；宿主传 `null` 时移除插件管理的 `attribution` 键）、全量接管冲突清理、HTTP MCP 工具服务、技能目录以及 `CLAUDE.md` 托管规则块（完整实现见 [`src/lib.rs`](src/lib.rs)）。

## `/model` 模型列表

Claude Code 在自定义 `ANTHROPIC_BASE_URL` 下默认只列内置档位，看不到网关里的其他模型。同步时插件把该 Agent 的全部模型写进 `~/.claude/settings.json` 的 `modelPicker`，并以 `replaceBuiltInOptions` 替换内置列表（仅当宿主经 `gateway.tier_models` 显式指定了档位模型、且宿主未传 `gateway.picker_tiers_hidden = true` 时，再为这些档位各留一行，标签形如「模型名 (Opus)」），这样可以直接在 Claude Code 的 `/model` 里切换网关模型。宿主可先在 `gateway.models` / `gateway.model_details` 里按 Agent 的模型列表勾选结果过滤，插件只列出收到的模型。

每行描述以 `via ZenPie` 结尾，这也是 ZenPie 认领这张列表的凭据：

- 你自己写的 `modelPicker` 不会被覆盖，解绑时也不会被删除；
- 设置了 `ANTHROPIC_CUSTOM_MODEL_OPTION` 时只追加、不替换，保留你自己加的那一行；
- 未在「档位模型」里单独指定子代理模型时，插件不写 `CLAUDE_CODE_SUBAGENT_MODEL`（子代理跟随会话模型或各自定义里的 `model`）；指定后会写入该变量，并在取消指定、解绑或关闭「同步模型配置」时清理旧值。
- 插件不整表覆盖或删除 `modelSettings`，也不清理其中已有的 `effortLevel`；思考强度只在宿主经 `gateway.reasoning_effort_changed = true` 标记用户改动时按 `gateway.reasoning_effort` 写入，其余同步不触碰 `effortLevel`、`CLAUDE_CODE_EFFORT_LEVEL` 与 `modelSettings` 中已有的值。
