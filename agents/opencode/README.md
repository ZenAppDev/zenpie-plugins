# OpenCode 适配器（`agent-opencode`）

这是 ZenPie 官方的 OpenCode 工具适配插件（`slot = "agent"`，`activation = "lazy"`，见 [`plugin.toml`](plugin.toml)），运行在本地 `zenpie-agent` 进程中，用于将 ZenPie 的模型目录、MCP 工具、技能库与规则同步给 OpenCode。

## 同步方式

插件运行在 Wasm 沙箱中，不直接读写磁盘。它生成 JSONC / Markdown 变更计划，由 ZenPie 展示 Diff 预览并自动备份原文件，确认后再写入。

## 管理的路径与能力

- **可执行探测**：`opencode`，以及 OpenCode Desktop（Stable / Beta / Dev）与 OpenCode (Rune) 在 Windows、macOS、Linux 上的默认安装路径（`probe_paths`）
- **配置文件**：`~/.config/opencode/opencode.json`、`$WORKSPACE/opencode.json`、`$WORKSPACE/.opencode/**`
- **规则文件**：`~/.config/opencode/AGENTS.md`、`$WORKSPACE/AGENTS.md`
- **技能目录**：`~/.config/opencode/skills/**`、`$WORKSPACE/.opencode/**`
- **同步内容**：模型清单（含图像输入模态与思考强度档位校验）、MCP 工具、技能库以及 `AGENTS.md` 托管规则块（完整实现见 [`src/lib.rs`](src/lib.rs)）。
