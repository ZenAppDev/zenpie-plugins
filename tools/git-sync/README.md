# GitHub 私有仓库同步（`tools-git-sync`）

通过 HTTPS 将 ZenPie 的配置、规则与加密密钥同步到个人 GitHub 私有仓库，无需安装本机 Git 或 Windows MSYS2。

## 核心特点

- **统一配置入口**：仓库地址、访问令牌、自动同步周期与加密恢复口令均在「设置 → 备份与同步」统一配置，插件详情页仅展示只读状态与跳转引导，避免双入口冲突。
- **不干扰 AI 对话工具列表**：`tools#discover-tools` 返回空列表，仅通过 `ui-decl#invoke-action` 向宿主提供通用远程同步后端能力（支持 `sync-backend-info` 动态能力发现与表单文案下发）。
- **私有仓库强制校验**：每次读写前都会核验仓库为私有（`private == true`）且具备写入权限，拒绝同步公开仓库与敏感凭据路径。
- **增量传输与本地缓存**：推送时按 Git Blob SHA-1 跳过未变更文件（含 `.gitignore`），本地树索引与 Blob 缓存使用有界 `LruCache`（32 棵树 / 256 个 Blob），支持离线快速比对。

## 清单与权限（`plugin.toml`）

- 插件 ID：`tools-git-sync`（版本 `0.0.5`，要求宿主 `>= 0.0.6`）
- 槽位：`tools`（多例模块 `default`）
- 最小权限：`http_allow_hosts = ["api.github.com"]`、`storage = true`
- 超时限制：`call_timeout_ms = 60000`
