# 一次性迁移：magpie → ZenPie（`scripts/magpie-migrate.sh`）

[English](README.md)

自包含的 `curl | sh` 迁移工具。通过正在运行的本机 `zenpied` 管理 API，导入 magpie 的供应商端点、供应商 API Key 和远程 MCP 服务。无需安装 Agent 插件或修改宿主，配置立即生效，无需重启 ZenPie。

## 环境要求

- macOS 或 Linux，装有 `python3`（只使用标准库，无需 pip）。
- 本机正在运行 ZenPie Desktop 或 `zenpied`。
- 已启用 `provider-std` 1.0.2 或更新版本。旧版无法读取 Desktop 的实例数组，脚本会拒绝继续。

- magpie 配置位于 `$XDG_CONFIG_HOME/magpie` 或 `~/.config/magpie`。
- 本机管理 Key：优先读取 `ZENPIE_ADMIN_KEY`，否则读取 ZenPie Desktop 创建的 `~/.zenpie/data/desktop-admin.key`。

> provider-std 1.0.2 尚未进入公开 registry。当前脚本适用于已安装该版本的用户（例如开发模式安装）；正式可用时间应与其发布对齐。

## 使用方法

先预览，不写入（默认行为）：

```bash
curl -fsSL https://raw.githubusercontent.com/ZenAppDev/zenpie-plugins/main/scripts/magpie-migrate.sh | sh -s -- --dry-run
```

如果内置 MCP 中枢未启用或外部 `mcp` 插件正在接管，脚本会跳过 MCP 并提示，供应商迁移继续进行。也可用 `--skip-mcp` 明确跳过 MCP。

核对摘要后执行：

```bash
curl -fsSL https://raw.githubusercontent.com/ZenAppDev/zenpie-plugins/main/scripts/magpie-migrate.sh | sh -s -- --apply --yes
```

只有无法访问 `/dev/tty` 时才必须传 `--yes`。真实终端和 `curl | sh` 都可以交互确认，提示中会显示将新建的实例数量。

选项：

| 选项 | 说明 |
| --- | --- |
| `--dry-run` | 只读并输出脱敏计划，不写入（默认）。 |
| `--apply` | 执行迁移。 |
| `--yes` | 跳过交互确认。 |
| `--no-refresh` | 导入 Key 后不刷新供应商模型列表。 |
| `--skip-mcp` | 跳过全部 MCP 服务，仅迁移供应商。 |
| `--allow-remote-admin` | 允许非回环管理地址；远程管理优先使用 SSH 隧道。 |
| `--version` | 输出脚本版本。 |

环境变量：

| 变量 | 说明 |
| --- | --- |
| `ZENPIE_ADMIN_URL` | 管理 API 基地址，默认 `http://127.0.0.1:3626`。 |
| `ZENPIE_ADMIN_KEY` | 管理 Key；未设置时读取 Desktop 的 Key 文件。 |
| `ZENPIE_HOME` | ZenPie 数据目录，默认 `~/.zenpie`。 |
| `MAGPIE_CONFIG_DIR` | 可选的 magpie 配置目录。 |
| `XDG_CONFIG_HOME` | 查找 magpie 配置时优先于 `~/.config`。 |

dry-run 会列出每个新建实例的 `id`、`protocol` 和完整 `base_url`，每个 KeyPool 要添加的 Key 数量，以及每个 MCP 服务的首段路径、其余路径/查询参数脱敏结果和 Agent 分配；被跳过的 MCP 服务会按原因分组显示，同一服务有多个问题时会出现在每个对应分组中。

## 迁移范围

- 能由 `provider-std` 表示的供应商端点：以 `/v1` 或 `/v1beta/openai` 结尾的 OpenAI Chat/Responses 地址、Anthropic 地址和 Gemini 原生地址。Azure `api-key` 鉴权、仅接受 Bearer 的 Anthropic 端点，以及会被多拼一个 `/v1` 的地址会跳过并提示。
- 供应商主 API Key 与 `keys[]` 中启用的条目，保留支持的标签、权重和优先级。绑定其它协议的 Key、停用 Key、临时停用 Key和套餐专用 Key 会跳过。
- 远程 Streamable HTTP MCP 服务及其当前静态 `headers`。宿主会在一次请求中创建服务、分配、主机授权和加密鉴权头池。
- 保留已有实例、自定义 label/protocol 字段、主机授权和 MCP 分配。重复执行不会重复创建端点、Key 或 MCP 服务。中断后重跑会为相同生成 ID 或带迁移标记的实例补齐 Key；Key 去重只比较密钥指纹，不依赖完整标签。

不迁移：OAuth App、订阅登录、`mcp-signins.json`、MCP 额外 `accounts[]`、AWS SigV4 等云凭据、模型勾选、路由组、搜索 API 和应用偏好。模型刷新使用 `sync_routes=false`，不会修改现有路由。

## 安全说明

- dry-run 只发起 `GET` 请求。
- 密钥只发送到本机管理 API，由 `zenpied` 使用本机 `MasterKey` 加密；不会向 `gateway.json` 写入明文 Key。
- 管理 Key 和业务密钥不会打印、不会进入进程参数，也不会经过环境变量配置的 HTTP 代理。错误输出会先脱敏。
- 非回环管理地址必须显式传 `--allow-remote-admin`；远程管理请使用 SSH 隧道或 HTTPS。
- `curl | sh` 会执行远程代码。生产环境请固定到具体 commit 的脚本 URL，并在执行前校验 SHA-256。
- 供应商 base URL 会完整显示，因为供应商导入已拒绝查询参数、片段和用户名密码。MCP URL 会原样迁移；dry-run 只显示首段路径，其余路径和查询参数值会隐藏。被隐藏部分若含 Token 仍会进入 ZenPie，导入后请改为鉴权头。

脚本不自动创建回滚快照。如需完整回滚，请先导出 ZenPie 配置快照。执行中途失败时，已导入的内容会保留；修正问题后重新执行同一命令即可续传。Key 写入按指纹幂等，实例已写入但 KeyPool 尚未写入的中断会在下次运行时补齐。

## 测试

```bash
python3 scripts/test-magpie-migrate.py
```

集成测试会启动模拟的本机管理 API，验证 dry-run 零写入、供应商与多 Key 迁移、MCP 鉴权头、旧对象字段保留、脱敏、重复执行幂等、中断续传、PTY 交互确认以及详细的跳过和刷新报告。
