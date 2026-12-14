# GitHub 私有仓库同步（`tools-git-sync`）

通过纯 HTTPS GitHub REST API 将 ZenPie 的配置、规则与端到端加密密钥同步到个人私有仓库，无需安装系统 Git 或 Windows MSYS2 运行时。

## 核心特点

- **不污染 AI 工具列表**：`tools#discover-tools` 返回空列表，仅通过 `ui-decl#invoke-action` 向宿主提供通用远程同步后端能力（支持 `sync-backend-info` 与 `remote-sync-info` 动态能力发现及同步表单文案下发）。
- **私有仓库强制校验**：每次读写前都会核验仓库为私有（`private == true`）且具备写入权限，拒绝同步公开仓库与敏感凭据路径。
- **增量 Blob 复用与有界缓存**：推送时按 Git Blob SHA-1 跳过未变更文件（含 `.gitignore`），本地树索引与 Blob 缓存使用有界 `LruCache`（32 棵树 / 256 个 Blob），支持离线快速比对。

## 清单与权限（`plugin.toml`）

- 插件 ID：`tools-git-sync`（版本 `0.0.4`，要求宿主 `>= 0.0.6`）
- 槽位：`tools`（多例模块 `default`）
- 最小权限：`http_allow_hosts = ["api.github.com"]`、`storage = true`
- 超时限制：`call_timeout_ms = 60000`
