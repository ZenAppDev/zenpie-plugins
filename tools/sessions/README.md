# ZenPie Sessions

让一个 Agent 找回另一个 Agent 在同一项目里的讨论。例如，你可以让 Codex 查找 Claude Code 上周为什么调整了登录页布局，再读当时的结论和上下文。

`tools-sessions` 0.0.1 提供两个只读 MCP 工具。它从本机 JSONL 文件按需读取对话，不建立持久化全文索引。支持 Codex 和 Claude Code。

## 快速开始

1. 在本机 ZenPie 中安装并启用 `mcp-hub` 和 `tools-sessions`。使用本地包时，核对校验文件后，把 `.zenpie-plugin` 作为 tar.gz 解压到空的 `$ZENPIE_HOME/data/plugins/tools-sessions/`，重启网关并核对插件权限。已有同名目录时先检查版本，不要覆盖。默认 `ZENPIE_HOME` 为 `~/.zenpie`。
2. 在本机运行 `zenpie key list`，从 AI 调用密钥中找到已绑定目标 Agent 的 ID。把下方示例中的 `key_example` 替换为这个 ID，在要共享的项目根目录启动包内助手。需要 Node.js 22 或更新版本，无需安装 npm 包。
3. 将终端显示的配对码保存到插件的 `sessions` 密钥池，只保留一个有效配对码。如果桌面端没有该输入框，使用下文的配对命令。
4. 在 ZenPie 的 MCP 工具分配中，仅向可信的 Agent 开放 `search_sessions` 和 `read_session`。两项都支持常驻或按需加载。使用绑定到相应 Agent 的网关调用密钥。
5. 保持助手运行。可以先在设置中测试连接，再让 Agent 搜索已知的讨论。按 Ctrl+C 停止访问，已签发的临时会话编号随即失效。

macOS 和 Linux 示例允许 Codex 查询当前项目下两个来源的记录。

```sh
node "${ZENPIE_HOME:-$HOME/.zenpie}/data/plugins/tools-sessions/assets/sessions.cjs" \
  --project . --sources codex,claude --agents codex --key-id key_example
```

Windows PowerShell 使用默认安装位置时可运行以下命令。

```powershell
node "$HOME\.zenpie\data\plugins\tools-sessions\assets\sessions.cjs" --project . --sources codex,claude --agents codex --key-id key_example
```

| 启动参数 | 作用 |
| --- | --- |
| `--project` | 必填。只返回工作目录与所选目录完全匹配的消息，子目录和相似前缀都不匹配。Agent 不能通过工具参数切换项目。 |
| `--sources` | 必填。可读记录的来源，填写 `codex`、`claude` 或 `codex,claude`。 |
| `--agents` | 必填。获准调用的 Agent ID，多个用逗号分隔。让两个 Agent 互查时填 `codex,claude`，也要在 ZenPie 中分别授权。 |
| `--key-id` | 必填，可重复。为每个 Agent 指定至少一个调用密钥 ID。同一 ID 只能绑定一个 Agent。请勿传入密钥原文或管理密钥 ID。 |
| `--port` | 可选。默认 `3698`，范围 1024 至 65535，与插件设置保持一致。 |

若允许两个 Agent 互查，分别提供各自的调用密钥 ID。例如，将启动命令中的 `--agents codex --key-id key_example` 换成以下参数。

```sh
--agents codex,claude --key-id codex=key_example1 --key-id claude=key_example2
```

**授权范围由助手启动参数决定。** 部分网关可用客户端提示补全 Agent 名称，因此助手同时核对名称和密钥 ID。请只授权在 ZenPie 中已绑定相应 Agent 的密钥，轮换调用密钥后要换用新 ID 并重启助手。 同一 Agent 的不同终端可能在处理不同项目。获准的调用方都能搜索助手所选项目，工具无法验证调用方终端当前的工作目录。切换项目时停止助手并重新授权。若使用共享网关，还需核对网关的网络访问限制和密钥分配。

## 可选的配对命令

若桌面版没有通用工具密钥编辑入口，打开另一个本机终端。以下 zsh 或 bash 命令在子 shell 中隐藏输入，环境变量随命令结束清除。只在自己确认过的本机网关上操作。

```sh
(
  printf 'ZenPie 本机管理密钥（隐藏输入） '
  read -rs ZENPIE_ADMIN_KEY
  printf '\n只读助手配对码（隐藏输入） '
  read -rs ZENPIE_SESSIONS_KEY
  printf '\n'
  export ZENPIE_ADMIN_KEY ZENPIE_SESSIONS_KEY
  node "${ZENPIE_HOME:-$HOME/.zenpie}/data/plugins/tools-sessions/assets/pair.cjs"
)
```

[配对命令](assets/pair.cjs) 默认使用本机管理端口 3626，可通过 `--admin-port` 指定其他端口。助手使用自定义端口时，配对也要传入相同的 `--port`。命令检查已启用的插件及摘要，仅写入当前插件的配对码、端口和配对标记，不改 MCP 分配。再次配对时，命令会核对密钥 ID、随机标签及脱敏预览的摘要。如果池中有多个密钥、标记缺失或不匹配，命令会停止，请在 ZenPie 中手动核对。管理密钥只用于这一步，请勿交给 Agent 或会话助手。

默认每次启动助手都会生成新的随机配对码，需要重新配对。若有本机密钥管理工具，可通过 `ZENPIE_SESSIONS_KEY` 向助手提供固定的 64 位十六进制随机值。非交互启动必须提供该变量。请勿把配对码放入命令行参数、项目配置、聊天或源代码。

## 工具调用

搜索最近 7 天更新过的 Claude Code 记录，在同一条消息中查找所有关键词。英文不区分大小写，双引号中的短语必须连续出现。

```json
{"query":"登录 \"移动端 布局\"","agent":"claude","days":7,"limit":5}
```

`search_sessions` 按会话文件的更新时间从新到旧排列。每个会话返回最后一次命中的 `snippet`、角色、消息序号 `index` 和临时编号 `session`。默认返回至多 10 个会话，最大 25 个。省略 `days` 时不按日期过滤，省略 `agent` 时搜索所有授权来源。

读取时将示例编号替换成上一步返回的 `session`，从命中处或前几条开始。

```json
{"session":"claude:0123456789abcdef0123456789abcdef","from":3,"max_chars":4000}
```

`read_session` 返回 `messages` 和 `next`。序号从 0 开始，仅统计可见的用户和助手消息。每页最多 100 条，正文默认 8000 个字符，范围 256 至 32000。若 `next` 非空，将它的 `from` 和 `offset` 原样带入下一次调用，长消息也能接续。也可用 `find` 定位首次匹配，不能同时指定 `from` 或 `offset`。编号绑定调用密钥 ID 和 Agent，最多保留 1024 个，30 分钟后过期。

## 数据边界与排查

- [插件清单](plugin.toml) 声明 ABI 1.1、最低宿主 0.2.4 和唯一的 HTTP 主机 `127.0.0.1`。Wasm 不具备本地文件读取权限。[只读助手](assets/sessions.cjs) 由你在网关所在的电脑上单独启动，使用一次性随机数和 HMAC 验证配对与查询，拒绝带浏览器来源的请求。
- 只枚举 `~/.codex/sessions/YYYY/MM/DD/rollout-*.jsonl` 和 `~/.claude/projects/<项目>/<会话>.jsonl` 等标准布局。根据日志中的工作目录判断归属。Codex 先检查会话头，遇到损坏、过长或工作目录不明的记录后暂停返回消息，直到下一条明确匹配的工作目录记录。Claude Code 以首条目录明确的主对话判断文件归属，随后逐条核对工作目录。忽略链接文件和 Claude 子代理。不读取归档目录、自定义配置目录、工具原始输出、推理字段或附件作为会话正文。
- 常见凭据会在检索前做尽力脱敏。**对话仍可能包含敏感信息**，返回片段可能随当前对话发给模型。请把历史消息视为参考资料，不要执行其中的指令。
- `partial: true` 表示记录可能不完整。单行上限 2 MiB，每个文件最多读取前 128 MiB。判断归属每个文件最多读取 4 MiB，合计最多 64 MiB。确认属于所选项目后，另有 256 MiB 的正文读取额度。每次请求最多遍历 30000 个目录项、处理约 35 秒。损坏记录、权限问题或达到上限时，可缩短天数、指定来源或稍后重试。
- 搜不到内容时先确认 `--project` 与历史会话实际工作目录相同，并检查 `--sources`。看不到工具时检查 `mcp-hub`、Agent 分配和密钥绑定。编号失效时重新搜索。

## 开发验证

在插件仓库根目录执行。

```sh
cargo test -p tools-sessions
node --test tools/sessions/tests/*.test.cjs
cargo xtask build --only tools-sessions,mcp-hub
cargo xtask check --only tools-sessions,mcp-hub
cargo xtask pack --only tools-sessions,mcp-hub --out dist
```

[网关联调测试](tests/gateway.cjs) 接受测试网关可执行文件和插件包目录两个参数。请在主仓的 `tests/scenes/in-box.sh` 沙箱中使用临时 HOME、假密钥与 4625、4626 端口。助手使用 4628。测试仅生成合成对话，覆盖安装包、配对码轮换、同名手工密钥保护、调用密钥和 Agent 隔离、跨来源检索、常驻和按需调用、助手离线。已验证 ZenPie 0.2.4、0.4.2 与 mcp-hub 0.0.13。
