# Dsh 适配器（`agent-dsh`）

这是 ZenPie 官方的 Dsh 工具适配插件（`slot = "agent"`，`activation = "lazy"`，见 [`plugin.toml`](plugin.toml)），运行在本地 `zenpie-agent` 进程中，用于将 ZenPie 的模型路由、MCP 工具、技能库与规则同步给 Dsh。

## 同步方式

插件运行在 Wasm 沙箱中，不直接读写磁盘。它生成 Plan-Only TOML / Markdown 变更计划，由 ZenPie 展示 Diff 预览并自动备份原文件，确认后再写入。

## 管理的路径与能力

- **可执行探测**：`dsh`
- **配置文件（TOML）**：`$CONFIG_DIR/dsh/config.toml`
- **规则文件**：`$CONFIG_DIR/dsh/AGENTS.md`、`$WORKSPACE/AGENTS.md`
- **技能目录**：`$CONFIG_DIR/dsh/skills/**`
- **同步内容**：模型路由与网关地址、MCP 工具服务、技能库以及 `AGENTS.md` 托管规则块（完整实现见 [`src/lib.rs`](src/lib.rs)）。
