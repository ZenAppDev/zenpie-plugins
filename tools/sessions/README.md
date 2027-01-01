# ZenPie Sessions

让当前 Agent 跨项目找回以前的讨论。例如，给 Codex 开放 Claude Code 的会话后，可以直接问「之前在哪个项目解决过登录超时？当时怎么修的？」即使忘了项目名，或原项目已经移走，也能从留在本机的历史记录中查找。

`tools-sessions` 0.0.2 提供 `search_sessions` 和 `read_session` 两个只读 MCP 工具。支持 Codex、Claude Code、Cursor、OpenCode 和 Kimi CLI。需要 Node.js 22.15 或更新版本，读取 SQLite 时使用 Node.js 内置模块，无需安装 npm 包。

Cursor 和 OpenCode 需要内置 SQLite 支持只读 URI。启动时会用内存数据库检查此能力。运行环境不支持时，升级 Node.js 或取消选择这两个来源即可继续使用其他来源。

## 在桌面端启动

1. 在本机网关安装、核对并启用 `mcp-hub` 和 `tools-sessions`。桌面端和网关都需支持「本机助手」。旧版宿主仍可按下文从终端启动。
2. 打开「工具 → 本机助手 → 会话助手」，只需勾选允许检索的会话来源。例如，想让 Codex 查询 Claude Code 记录，在这里选 Claude Code。
3. 核实来源与版本后，确认允许执行插件内的 Node.js 脚本并点击「启动」。脚本以本机用户身份运行，不受 Wasm 沙箱限制。网关会检查已确认的包摘要，复用唯一有效的配对码，密钥池为空时在监听成功后创建配对码。
4. 在工具列表中，把 `search_sessions` 和 `read_session` 分配给可信的本机 Agent，例如 Codex。两项工具都支持常驻或按需加载。授权的会话片段可能随请求发送给模型。

**会话来源决定能查哪些记录，MCP 工具分配决定谁可以查。** 所选来源涵盖所有项目。助手可以在尚未接入 Agent 时启动。网关在每次调用时核对已有连接的身份和工具分配，无需在助手里再配置调用密钥。分配或撤销工具、轮换调用密钥后，无需重启助手。不同连接使用不同密钥时，不能互用临时会话编号。

新版网关只向直接连接到本机、且已绑定 Agent 的 MCP 调用提供本机身份。网页、远程或带转发标记的请求、仅靠请求头自报 Agent 的调用，以及未经过 MCP 工具分配的调用无法读取会话。请勿将本机端口通过代理或隧道转发给他人。

更改会话来源后，点击「重启」应用。助手由本机网关托管，关闭桌面窗口且网关仍运行时可以继续使用。停止、重启或退出网关会使临时编号和内存索引失效。网关不会在下次启动时自动恢复授权。停用插件、更改端口或更改配对码后，网关会停止对应的助手。不要同时从终端启动占用相同端口的助手。

## 从终端启动

**从 0.0.1 升级**　旧版的 `--project` 参数已移除。含该参数的命令会停止并提示迁移。请先确认允许已选调用方检索所选来源的所有项目，再去掉旧参数重启。

1. 在本机 ZenPie 中安装并启用 `mcp-hub` 和 `tools-sessions`。使用本地包时，核对校验文件后，把 `.zenpie-plugin` 作为 tar.gz 解压到空的 `$ZENPIE_HOME/data/plugins/tools-sessions/`，重启网关并核对插件权限。已有同名目录时先检查版本，不要覆盖。默认 `ZENPIE_HOME` 为 `~/.zenpie`。
2. 选择需要检索的会话来源，从任意工作目录启动包内助手。新版网关使用下方示例，旧版网关请先阅读兼容模式说明。
3. 在插件高级设置中保存终端显示的配对码，`sessions` 密钥池中只保留一个有效配对码。如果桌面端没有该输入框，使用下文的配对命令。
4. 在 ZenPie 的 MCP 工具分配中，仅向可信的 Agent 开放 `search_sessions` 和 `read_session`。两项都支持常驻或按需加载。使用绑定到相应 Agent 的网关调用密钥。
5. 保持助手运行。可以先在设置中测试连接，再让 Agent 搜索已知的讨论。按 Ctrl+C 停止访问，已签发的临时会话编号随即失效。

macOS 和 Linux 示例开启 Codex 和 Claude Code 两个来源。

```sh
node "${ZENPIE_HOME:-$HOME/.zenpie}/data/plugins/tools-sessions/assets/sessions.cjs" \
  --sources codex,claude
```

Windows PowerShell 使用默认安装位置时可运行以下命令。

```powershell
node "$HOME\.zenpie\data\plugins\tools-sessions\assets\sessions.cjs" --sources codex,claude
```

| 启动参数 | 作用 |
| --- | --- |
| `--sources` | 必填。只枚举选中的来源，任选 `codex,claude,cursor,opencode,kimi` 中的一项或多项，用逗号分隔。 |
| `--port` | 可选。默认 `3698`，范围 1024 至 65535，与插件设置保持一致。 |

### 旧网关兼容模式

缺少本机身份信息的旧网关（包括 0.2.4）默认无法查询。建议更新网关。暂时无法升级时，可在终端用 `zenpie key list` 查看已经绑定 Agent 的调用密钥 ID，给上面的启动命令追加 `--agents codex --key-id key_example`。只填写 ID，不传入密钥原文或管理密钥。多个 Agent 分别指定，例如 `--agents codex,claude --key-id codex=key_a --key-id claude=key_b`。

旧命令的调用方限制会保留，缺少其中一项会拒绝启动。兼容模式下更换调用密钥 ID 后需要重启助手。旧网关无法提供本机来源校验，请仅在未对外开放且启用 `mcp-hub` 的本机网关使用此模式。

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

从终端手动启动时，默认每次都会生成新的随机配对码，需要重新配对。若有本机密钥管理工具，可通过 `ZENPIE_SESSIONS_KEY` 向助手提供固定的 64 位十六进制随机值。非交互启动必须提供该变量。请勿把配对码放入命令行参数、项目配置、聊天或源代码。

## 工具调用

搜索最近 7 天更新过的 Claude Code 记录，在同一条消息中查找所有关键词。英文不区分大小写，双引号中的短语必须连续出现。

```json
{"query":"登录 \"移动端 布局\"","agent":"claude","days":7,"limit":5}
```

`search_sessions` 按会话更新时间从新到旧排列。历史记录包含工作目录时，结果附带目录末级名称 `workspace`，方便辨认项目。该名称只作提示，可能重名。每个会话返回最后一次命中的 `snippet`、角色、消息序号 `index` 和临时编号 `session`。默认返回至多 10 个会话，最大 50 个。省略 `days` 时不按日期过滤，省略 `agent` 时搜索所有授权来源。

例如，搜索 OpenCode 历史中的 `read_file`，同时查看前后各两条可见消息。

```json
{"query":"read_file","agent":"opencode","context":2,"include_tools":true}
```

`context` 取 0 至 3，默认 0。开启时，`before` 和 `after` 按时间顺序各展示至多指定数量的摘要，每条最多 160 个正文字符。`include_tools` 默认关闭。开启后把记录中能确认的工具调用名作为 `role: "tool"` 加入搜索和分页，无参数、命令或返回内容。两个选项可以单独使用。

读取时将示例编号替换成上一步返回的 `session`，从命中处或前几条开始。

```json
{"session":"claude:0123456789abcdef0123456789abcdef","from":3,"max_chars":4000}
```

`read_session` 返回 `messages` 和 `next`。序号从 0 开始，默认只统计可见的用户和助手消息。临时编号保留搜索时的 `include_tools` 选项，确保两项工具的消息序号一致。每页最多 100 条，正文默认 8000 个字符，范围 256 至 32000。若 `next` 非空，将 `from` 和 `offset` 原样带入下一次调用，长消息也能接续。也可用 `find` 定位首次匹配，不能同时指定 `from` 或 `offset`。编号绑定调用密钥 ID 和 Agent，最多保留 1024 个，30 分钟后过期。

## 本机记录和增量检索

| 来源 | 默认位置与会话识别 |
| --- | --- |
| Codex | `~/.codex/sessions/YYYY/MM/DD/rollout-*.jsonl`。核对会话头和会话 ID，忽略拼接的新会话。 |
| Claude Code | `~/.claude/projects/<项目>/<会话>.jsonl`。核对会话 ID，忽略子代理。 |
| Cursor | 编辑器使用系统应用数据目录下的 `Cursor/User/globalStorage/state.vscdb`，CLI 使用 `~/.cursor/chats/*/<会话>/store.db`，另支持 `~/.cursor/projects/*/agent-transcripts/` 下的 JSONL。只读取主会话引用的消息，同一会话按上述顺序去重。 |
| OpenCode | `~/.local/share/opencode/opencode.db`。支持 `session` 与 `session_v2`，同时存在时以新版归属为准。仅当数据库不存在时读取同目录的 `storage/{session,message,part}` 旧版 JSON 文件，逐级验证会话、消息和片段 ID。 |
| Kimi CLI | `~/.kimi/sessions/<工作目录摘要>/<会话>/context.jsonl` 和 `~/.kimi-code/sessions/*/*/agents/main/wire.jsonl`。新版读取主线程的用户回合，忽略后台事件。 |

每个助手进程在内存中为至多 2048 个会话保存字符和相邻字符对的位图，位图合计最多 8 MiB。后续查询能跳过确定不匹配的未变会话，可能命中的内容仍需重新读取、核对会话身份并脱敏。日志文件、会话元数据或数据库及其 WAL 变化时，相关索引失效。数据库更新会使该库关联的会话重新参与检索。助手不落盘保存索引、正文或搜索词。

## 数据边界与排查

- [插件清单](plugin.toml) 声明 ABI 1.1、最低宿主 0.2.4 和唯一的 HTTP 主机 `127.0.0.1`。Wasm 不具备本地文件读取权限。[只读助手](assets/sessions.cjs) 由你在网关所在的电脑上单独启动，使用一次性随机数和 HMAC 验证配对与查询，拒绝带浏览器来源的请求。
- 只枚举上表的标准目录，跳过链接文件。不扫描项目文件，不根据记录里的路径访问磁盘。遇到损坏或过长的 Codex 记录时，暂停读取该会话直到下一条可识别的回合。未支持归档或自定义配置目录。工具原始输出、推理字段和附件不会作为会话正文返回。
- 常见凭据会在检索前做尽力脱敏。**对话仍可能包含敏感信息**，返回片段可能随当前对话发给模型。请把历史消息视为参考资料，不要执行其中的指令。
- `partial: true` 表示记录可能不完整。单行上限 2 MiB，每个文件最多读取前 128 MiB。每次查询最多读取 64 MiB 的元数据和 256 MiB 的正文。每次请求最多遍历 30000 个目录项、处理约 35 秒。损坏记录、权限问题或达到上限时，可缩短天数、指定来源或稍后重试。
- 搜不到内容时先检查 `--sources`、时间范围和客户端本机记录是否仍在。看不到工具时检查 `mcp-hub`、Agent 分配和密钥绑定。编号失效时重新搜索。

## 开发验证

在插件仓库根目录执行。

```sh
cargo test -p tools-sessions
node --test tools/sessions/tests/*.test.cjs
cargo xtask build --only tools-sessions,mcp-hub
cargo xtask check --only tools-sessions,mcp-hub
cargo xtask pack --only tools-sessions,mcp-hub --out dist
```

[托管测试](tests/managed.cjs) 依次接收支持助手管理的本机网关、插件包目录（`mcp-hub`、`tools-browser`、`tools-sessions`）及 `zenpie-browser` 可执行文件。请在下述 Unix 沙箱内运行，额外使用 4627 端口。可在沙箱内分别设置以下变量。

- `TEST_GATEWAY_CRASH=1` 验证网关异常退出后的清理。
- `ZENPIE_TEST_OLD_NODE` 指向 Node.js 22.13.0，验证只读 URI 不可用时的提示以及其他来源仍可使用。
- `ZENPIE_TEST_GUI` 指向 debug 版 `zenpie-gui`，切换到[真实桌面回归](tests/desktop.cjs)，验证无需配置调用密钥即可选择来源、双助手启停、重开窗口后恢复状态和页面清理。可将 `ZENPIE_TEST_CAPTURE_DIR` 设为已有的临时目录，保存待启动和运行中两个状态的截图。

[网关联调测试](tests/gateway.cjs) 接受测试网关可执行文件和插件包目录两个参数。请在主仓的 `tests/scenes/in-box.sh` 沙箱中使用临时 HOME、假密钥与 4625、4626 端口。助手使用 4628。测试仅生成合成对话，覆盖安装包、配对码轮换、同名手工密钥保护、调用密钥和 Agent 隔离、跨来源检索、常驻和按需调用、助手离线。旧网关（如 0.2.4 或未提供 `local_mcp_agent` 的 0.4.2）需设置 `ZENPIE_TEST_LEGACY_GATEWAY=1`，先验证默认拒绝访问，再验证显式兼容模式。
