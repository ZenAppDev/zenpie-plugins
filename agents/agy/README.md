# Antigravity CLI 适配器（`agent-agy`）

这是 ZenPie 官方的 [Antigravity CLI](https://antigravity.google)（`agy`）工具适配插件（`slot = "agent"`，`activation = "lazy"`，见 [`plugin.toml`](plugin.toml)），运行在本地 `zenpie-agent` 进程中，用于将 ZenPie 的模型目录与思考强度档位、全局 MCP 工具、技能库与 `AGENTS.md` 规则同步给 `agy`。

## 同步方式

插件运行在 Wasm 沙箱中，不直接读写磁盘。它生成 JSON / JSONC / Markdown 变更计划，由 ZenPie 展示 Diff 预览并自动备份原文件，确认后再写入。

## 管理的路径与能力

- **可执行探测**：`agy`（并附带常见用户安装路径探测：`~/.local/bin/agy`、`~/.gemini/antigravity-cli/bin/agy`、`%LOCALAPPDATA%/agy/agy.exe`）
- **独立模型设置文件**：`~/.gemini/antigravity-cli/zenpie-settings.json`（由 ZenPie 独立维护，不改动原 `~/.gemini/antigravity-cli/settings.json`）：
  - 将网关模型以 `zenpie/<model-id>` 登记到 `customModelsConfig.customModels`（`apiProvider = "API_PROVIDER_GOOGLE_GEMINI"`），并设置 `modelProvider = "gemini"` 与默认 `model`；
  - `agy` 对自定义模型不支持 `/effort` 切换；当某个模型支持至少 2 档 `agy` 接受的 `thinkingLevel`（`low`、`medium`、`high`、`xhigh`、`max`）时，额外列出 `zenpie/<model-id>:<level>` 变体供 `/model` 或 `--model` 选择；
  - **合并共管（`merge`）**模式下，只读读取 `~/.gemini/antigravity-cli/settings.json` 并携带用户自有的非 `zenpie/` 自定义模型，避免 `--settings` 整块覆盖 `customModels`；**覆盖本地（`full_takeover`）**模式下仅保留 ZenPie 网关模型；
  - **关闭接管（解绑）或取消勾选「同步模型配置」**时直接删除 `zenpie-settings.json`，原 `settings.json` 全程不被修改。
- **全局 MCP 配置**：`~/.gemini/config/mcp_config.json`（写入 `mcpServers.zenpie` Streamable HTTP `url` 与可选 `Authorization` 请求头）
- **规则文件**：`~/.gemini/config/AGENTS.md`、`$WORKSPACE/AGENTS.md`（受管 Markdown 区块）
- **技能目录**：`~/.gemini/config/skills/**`、`$WORKSPACE/.agents/skills/**`（静态模式技能副本与按需 `zenpie-skills` 路由技能）
- **Shell 自动包装权限**：`capabilities.shell_wrapper = true`（仅声明静态 `launch` 元数据，由宿主经用户确认后在 Shell 配置中写入固定受管包装块，插件自身不提供 Shell 脚本，也不向 Shell 配置写入任何密钥）

## 启动与环境变量接入

`agy` 仅从启动环境变量读取 Gemini 网关地址与密钥，且通过 `--settings` 加载临时配置，避免修改 `settings.json` 导致 Google 账号登录与 `agy remote-control` 失效。此外，`agy` 在非交互（如 `-p`）及部分对话模式下需要显式传入 `--model zenpie/<model-id>`，才能在所有模式中稳定解析自定义 BYOM 模型。

### 方式一：Shell 自动接管（推荐）

在 ZenPie 桌面端确认开启 `agy` 的 Shell 自动接管后，宿主会在 Shell 配置文件中写入受管包装块并委托给 `zenpie agent run agy`：

- 日常运行 `agy`（或 `agy -p "..."`）时，自动注入 `GOOGLE_GEMINI_BASE_URL`、`GEMINI_API_KEY`、`--settings ~/.gemini/antigravity-cli/zenpie-settings.json` 以及当前默认 `--model`（若用户未手动传 `--model`）；
- 运行 `agy remote-control`（及 `--remote-control` / `-remote-control`）时命中 `plain_args`，原样透传给真实 `agy` 走 Google 登录；
- 解绑或取消同步模型后，`zenpie agent run agy` 自动透明透传原生 `agy`。

如需在当前已打开的终端立即生效，重载 Shell 配置（如 `source ~/.zshrc`）或直接执行 `zenpie agent run agy`。

### 方式二：手动启动与自定义 Shell 函数

若未启用 Shell 自动接管，或需要在已有终端中临时手动运行，可按以下方式启动（`GOOGLE_GEMINI_BASE_URL` 填 ZenPie 网关根地址，不含 `/v1`，`<model-id>` 与 `zenpie-settings.json` 中登记的模型 ID 对应）：

```bash
GOOGLE_GEMINI_BASE_URL="http://127.0.0.1:3625" \
GEMINI_API_KEY="<ZenPie 专属密钥>" \
agy --settings ~/.gemini/antigravity-cli/zenpie-settings.json \
    --model "zenpie/<model-id>"
```

如需自行在 Shell 配置中添加轻量函数（保留 `agy remote-control` 原样走 Google 登录、日常对话走 ZenPie 网关并自动携带 `--model`）：

```bash
agy() {
  case "$1" in
    remote-control|--remote-control|-remote-control)
      command agy "$@"
      ;;
    *)
      GOOGLE_GEMINI_BASE_URL="http://127.0.0.1:3625" \
      GEMINI_API_KEY="<ZenPie 专属密钥>" \
      command agy \
        --settings "$HOME/.gemini/antigravity-cli/zenpie-settings.json" \
        --model "zenpie/<model-id>" \
        "$@"
      ;;
  esac
}
```

完整同步实现与清单定义见 [`src/lib.rs`](src/lib.rs) 与 [`plugin.toml`](plugin.toml)。
