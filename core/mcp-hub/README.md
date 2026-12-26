# MCP 工具中心（`mcp-hub`）

> 版本：`0.0.12` · 最低宿主版本：`0.0.8`

`mcp-hub` 是 ZenPie 的独占 MCP 总控插件（`mcp` 槽位，`cardinality = "exclusive"`，eager 启用），在桌面端侧边栏「工具与技能」中展示。它负责聚合远程/本机 MCP 服务、扩展工具插件与联邦对等节点工具，并按「启用状态 × 目标 AI 工具 × 常驻/按需加载」三维矩阵控制每个客户端可见的工具清单。本插件不包含内置搜索引擎或媒体生成实现；联网搜索由 [`tools-web-search`](../../tools/web-search/README.md) 提供，图像与视频生成由 [`tools-media-gen`](../../tools/media-gen/README.md) 提供，两者均通过同一套三维矩阵管理。

## 使用方式

在设置页添加上游 MCP 服务后，按需配置分配规则：勾选可见的 AI 工具，并选择静态常驻（直接下发完整 Schema）或动态按需（先通过 `zenpie_find_tools` 检索再按需展开 Schema）。

支持三类工具来源：

- **远程、内网与本机 HTTP / HTTPS 服务（`url`）**：支持 JSON 与 SSE 形态的 Streamable HTTP，在宿主易失内存中自动复用 `mcp-session-id`（会话失效时自动重握手）。同时支持 **加密请求头 / API Key** 与 **OAuth 2.1 浏览器授权登录**（RFC 9728 受保护资源元数据发现、RFC 8414 / OIDC 授权服务器发现、RFC 7591 动态客户端注册 DCR、静态自建 OAuth App、PKCE S256、RFC 8707 `resource` 与自动 `refresh_token` 续期）。所有令牌与静态 `client_secret` 全部加密保存在宿主 KeyPool 中，绝不写入插件明文存储；跨主机访问外部 OAuth 授权服务器或令牌端点时按需返回 `needs_host_grant`，由宿主向用户显式授权后再继续。支持任意合法的 `http://` 与 `https://` 地址（含公司内网域名、RFC1918、Tailscale/CGNAT 与 `localhost`），持续拦截 `0.0.0.0`、组播及链路本地/云元数据地址（`169.254.0.0/16`、`fe80::/10`）。
- **本机 stdio 子进程服务（`command`、`args`、`env`）**：由宿主通过 `mcp_stdio_call` 受控派生并清理进程树。环境变量仅保存 KeyPool 名称引用，不落盘明文、不进日志。
- **其他来源工具**：`Slot::Tools` 插件反射工具（`tool:<plugin_id>::<name>`，展示名称、摘要与检索关键词直接读取自插件描述元数据）以及对等节点工具（`peer:<peer_id>`）。未配置分配记录的条目默认隐藏。

完整设置结构定义于 [`src/lib.rs`](src/lib.rs)。设置页支持粘贴导入 `mcpServers` JSON、裸 URL、`curl` 或 `claude mcp add` 命令（自动脱敏密钥并转入 KeyPool），以及搜索官方精选、Official MCP Registry、Glama 和 Smithery 四个黄页目录。

## 权限说明

- `allow_local_http`：允许访问用户显式配置的本机与内网 HTTP/HTTPS 端点，`0.0.0.0`、组播、链路本地与云元数据地址（`169.254.0.0/16`、`fe80::/10`）始终拦截。
- `http_allow_hosts` 包含 `zenappdev.github.io`，用于拉取官方精选目录 `https://zenappdev.github.io/zenpie-plugins/catalogs/mcp-curated.json`。
- `mcp_stdio`：允许通过宿主桥接派生本机 stdio MCP 子进程；无界面/远端服务模式下默认关闭，需启动参数显式开启。

## 限制

- 联邦对等节点工具由宿主单跳转发，未配置分配规则前默认不可见。
- `tool:*` 插件工具的 Schema 展开和实际执行由宿主直接路由至对应 `Slot::Tools` 插件，`mcp-hub` 仅负责可见性与渐进式检索。
