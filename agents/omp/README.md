# Oh My Pi 适配器（`agent-omp`）

这是 ZenPie 官方的 Oh My Pi（`omp`）工具适配插件（`slot = "agent"`，`activation = "lazy"`，见 [`plugin.toml`](plugin.toml)），运行在本地 `zenpie-agent` 进程中，用于将 ZenPie 的模型路由、角色配置、原生 MCP 工具、技能库与规则同步给 Oh My Pi。

## 同步方式

插件运行在 Wasm 沙箱中，不直接读写磁盘。它生成 YAML / JSON / Markdown 变更计划，由 ZenPie 展示 Diff 预览并自动备份原文件，确认后再写入。

## 管理的路径与能力

- **可执行探测**：`omp`（并附带常见用户安装路径探测：`~/.local/bin/omp`、`~/.bun/bin/omp`、`%LOCALAPPDATA%/omp/omp.exe`）
- **配置文件**：`~/.omp/agent/config.yml`、`~/.omp/agent/models.yml`、`~/.omp/agent/mcp.json`、`$WORKSPACE/.omp/**`
- **规则文件**：`~/.omp/agent/AGENTS.md`、`$WORKSPACE/AGENTS.md`
- **技能目录**：`~/.omp/agent/skills/**`、`$WORKSPACE/.omp/**`
- **同步内容**：YAML 模型清单、`modelRoles` 角色路由与思考强度、原生 `mcp.json` 工具、技能库以及 `AGENTS.md` 托管规则块（完整实现见 [`src/lib.rs`](src/lib.rs)）。
