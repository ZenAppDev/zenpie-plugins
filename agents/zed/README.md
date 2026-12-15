# Zed Editor 适配器（`agent-zed`）

这是 ZenPie 官方的 Zed 编辑器适配插件（`slot = "agent"`，`activation = "lazy"`，见 [`plugin.toml`](plugin.toml)），运行在本地 `zenpie-agent` 进程中，用于将 ZenPie 的模型、系统钥匙串凭据、MCP 工具、Prompt 模板与规则同步给 Zed 编辑器。

## 同步方式

插件运行在 Wasm 沙箱中，不直接读写磁盘。它生成 JSONC / Markdown 变更计划，同步模型时再附带一条 `keychain` 操作，由 ZenPie 展示 Diff 预览、自动备份原文件，并把网关访问密钥写入系统钥匙串，Zed 直接读取，无需手动粘贴 API Key。

## 管理的路径与能力

- **可执行探测**：`zed`
- **配置文件**：`$CONFIG_DIR/zed/settings.json`、`$WORKSPACE/.zed/settings.json`
- **规则与 Prompt 模板**：`$CONFIG_DIR/zed/AGENTS.md`、`$CONFIG_DIR/zed/prompts/**`、`$WORKSPACE/.rules`
- **同步内容**：OpenAI 兼容模型清单（含图像输入能力标记）、系统钥匙串密钥、MCP 工具服务、Prompt 模板与规则文件（Zed 原生使用 Prompt 模板而非目录式 skills 技能库；完整实现见 [`src/lib.rs`](src/lib.rs)）。
- **钥匙串条目**：server 为 `settings.json` 里的 `api_url`（网关 `/v1` 地址），账号 `Bearer`，免授权读取的 App 为 Zed（`dev.zed.Zed`）与 Zed Preview（`dev.zed.Zed-Preview`）。目前由 ZenPie 在 macOS 上写入，其他系统仍需从 `.zenpie/data/desktop-agent-keys.json` 复制后粘贴到 Zed。关闭模型同步或解绑时，ZenPie 会删除它写入的条目。
