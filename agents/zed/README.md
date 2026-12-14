# Zed Editor 适配器（`agent-zed`）

这是 ZenPie 官方的 Zed 编辑器适配插件（`slot = "agent"`，`activation = "lazy"`，见 [`plugin.toml`](plugin.toml)），运行在本地 `zenpie-agent` 进程中，用于将 ZenPie 的模型、系统钥匙串凭据、MCP 工具、Prompt 模板与规则同步给 Zed 编辑器。

## 同步方式

插件运行在 Wasm 沙箱中，不直接读写磁盘。它生成 JSONC / Markdown 变更计划并声明 `desktop_key_store` 钥匙串交付元数据，由 ZenPie 展示 Diff 预览、自动备份原文件并将网关访问密钥安全写入系统钥匙串。

## 管理的路径与能力

- **可执行探测**：`zed`
- **配置文件**：`$CONFIG_DIR/zed/settings.json`、`$WORKSPACE/.zed/settings.json`
- **规则与 Prompt 模板**：`$CONFIG_DIR/zed/AGENTS.md`、`$CONFIG_DIR/zed/prompts/**`、`$WORKSPACE/.rules`
- **同步内容**：OpenAI 兼容模型清单（含图像输入能力标记）、系统钥匙串密钥（`zed:url={api_url}`）、MCP 工具服务、Prompt 模板与规则文件（Zed 原生使用 Prompt 模板而非目录式 skills 技能库；完整实现见 [`src/lib.rs`](src/lib.rs)）。
