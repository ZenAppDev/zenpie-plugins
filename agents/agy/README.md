# Antigravity CLI 适配器（`agent-agy`）

这是 ZenPie 官方的 [Antigravity CLI](https://antigravity.google)（`agy`）接入插件（`slot = "agent"`、`activation = "lazy"`，见 [plugin.toml](plugin.toml)），运行在本地 `zenpie-agent` 进程中，负责同步**全局 MCP、全局规则与原生技能**，并在界面明确提示「agy 不支持模型接入」。

## 模型：不支持接入

**agy 不支持通过本插件接入 ZenPie 模型网关或思考档位。**

- 插件不会写入 `~/.gemini/antigravity-cli/settings.json` 或任何 `settings.json`，也不会注入环境变量或包装启动命令（0.0.5 起移除 `shell_wrapper`）。
- `list-agents` 返回的 `auth_delivery` 为：
  - `kind = "manual_override"`、`agent_key_id = "agy"`
  - `notice`：「agy 不支持模型接入，请在 agy 内使用官方模型与登录配置；ZenPie 仅同步 MCP、GEMINI.md 规则与技能。」
- 模型与登录方式请在 agy 自身配置中完成。

## 同步落点（仅全局）

桌面端全局同步到 `~/.gemini/config`（对应清单 `agent_paths`）：

| 维度 | 路径 | 写入格式 |
| --- | --- | --- |
| MCP | `~/.gemini/config/mcp_config.json` | `mcpServers.zenpie`，HTTP 地址写 `serverUrl`（不是 `url`），有网关 Key 时写 `headers.Authorization = "Bearer <key>"`。与 `agy mcp add --header "Authorization: Bearer ..." zenpie <mcp-url>` 生成的格式一致。 |
| 规则 | `~/.gemini/config/GEMINI.md` | 受管 Markdown 区块（不写 `AGENTS.md`）。 |
| 技能 | `~/.gemini/config/skills/<name>` | `progressive_skills = false`：技能直接平铺成独立的原生技能目录，不包 `zenpie-skills` 路由，由 agy 原生按需加载。 |

### 维度开关与解绑

本插件用 `agent_plugin!(clean_dimensions(PROFILE))`（kit `plan_clean`）导出，开启维度关闭清理：

- 关闭「同步 MCP」（`sync_mcp = false`）或解绑：删除 `mcp_config.json` 中的 `mcpServers.zenpie`，保留用户其它 MCP 服务器和文件内其它键；若文件或该键不存在则不产生删除操作。
- 关闭「同步规则」或规则文本为空（输入缺省 `rules`、`rules: null` 或纯空白，或解绑）：移除 `GEMINI.md` 中属于本插件的受管区块，保留区块外用户内容；移除与写入均由宿主受管区块编辑器执行（宿主校验当前区块 sha256，手改过 GEMINI.md 区块时按宿主规则提示 Drift 并中止该文件写入）。
- 解绑：按传入技能名移除 `~/.gemini/config/skills` 下对应技能副本。

## 0.0.4 旧配置自动清理

0.0.4 曾写入模型伴随配置并把规则写到 `AGENTS.md`。0.0.5 在每次同步与解绑时顺手清理旧残留（路径保留在 `agent_paths` 中仅供清理，不在 `describe` 配置表中展示）：

- `~/.gemini/antigravity-cli/zenpie-settings.json`：若文件存在则删除；不存在则不产生操作。
- `~/.gemini/config/AGENTS.md`：剪除其中 `owner="agent-agy"` 的受管区块（`<!-- zenpie:begin owner="agent-agy" ... -->` 到 `<!-- zenpie:end -->` 整段），保留区块外用户原文；若文件只剩空白则删除空文件。其它插件的区块不动。
  - 剪块按标记文本定位，不校验区块内 sha，因此用户手改过的旧区块也能直接清掉且不会触发宿主 Drift 报错。
  - 上述读取若遇到文件超过 1 MiB 上限会返回错误提示，请先手动精简该文件。

## 安装检测与清单能力

- `probe_binaries = ["agy"]`：宿主在 `PATH` 及常见安装目录中查找 `agy` 可执行文件以显示「已检测」。
- `probe_paths` 为空：未安装 `agy` 时不会仅凭配置目录就误判已安装。
- `min_host_version = "0.1.5"`，`license = "MIT"`，不声明 `shell_wrapper`。完整字段以 [plugin.toml](plugin.toml) 为准。

## 本地构建与验证

```bash
cargo xtask build
cargo test -p agent-agy
cargo xtask check
```

发布由仓库 [release.yml](../../.github/workflows/release.yml) 在合入 `main` 后自动完成（仅构建尚未有 GitHub Release 的 `agent-agy-v<version>` 版本并同步 `registry.json`）。
