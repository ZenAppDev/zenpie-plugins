# Pi Agent 适配器（`agent-pi`）

这是 ZenPie 官方的 Pi Agent 工具适配插件（`slot = "agent"`，`activation = "lazy"`，见 [`plugin.toml`](plugin.toml)），运行在本地 `zenpie-agent` 进程中，用于将 ZenPie 的模型配置、原生 MCP 工具、技能库与规则同步给 Pi Agent。

## 同步方式

插件运行在 Wasm 沙箱中，不直接读写磁盘。它生成 JSON / Markdown 变更计划，由 ZenPie 展示 Diff 预览并自动备份原文件，确认后再写入。

## 管理的路径与能力

- **可执行探测**：`pi`
- **配置文件**：`~/.pi/agent/settings.json`、`~/.pi/agent/models.json`、`~/.pi/agent/mcp.json`、`$WORKSPACE/.pi/**`
- **覆盖本地备份路径**：`~/.pi/agent/mcp-adapter.json`、`~/.pi/agent/mcp-adapter.json.bak`（项目级同步复用于 `$WORKSPACE/.pi/**`）
  - 当用户安装过第三方扩展 `pi-mcp-adapter` 时，该扩展会读取 `mcp-adapter.json` 且优先级高于原生 `mcp.json`。因此仅在**覆盖本地（`full_takeover`）且勾选同步 MCP** 时，若对应作用域存在 `mcp-adapter.json`，插件会通过 Plan-Only 计划将其原样备份为同目录 `mcp-adapter.json.bak` 并移除原文件（合并共管与解绑模式不触碰）；同时 `detect` 也会探测全局 `mcp-adapter.json` 中残留的私有 MCP 服务。
- **规则文件**：`~/.pi/agent/AGENTS.md`、`$WORKSPACE/AGENTS.md`
- **技能目录**：`~/.pi/agent/skills/**`、`$WORKSPACE/.pi/**`
- **同步内容**：模型清单与思考强度、原生 `mcp.json` 工具、技能库以及 `AGENTS.md` 托管规则块（完整实现见 [`src/lib.rs`](src/lib.rs)）。
