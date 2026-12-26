# GitHub 私有仓库同步（`tools-git-sync`）

通过 HTTPS 把 ZenPie 的配置、规则和加密密钥同步到你的 GitHub 私有仓库，不用在本机装 Git 或 Windows MSYS2。

## 核心特点

- **仓库地址粘贴一次就行**：「设置 → 备份与同步 → 连接设置」只有一个仓库输入框，直接粘贴 `owner/repo`、`github.com/owner/repo` 或完整 URL（HTTPS / SSH / SCP，带不带 `.git` 都行），插件自动拆出用户名和仓库名，不用分开填。
- **统一配置入口**：仓库地址、访问令牌、自动同步周期与加密恢复口令都在「设置 → 备份与同步」配置，插件详情页只展示只读状态和入口指引，避免两处配置打架。
- **不干扰 AI 对话工具列表**：`tools#discover-tools` 返回空列表，只通过 `ui-decl#invoke-action` 向宿主提供远程同步后端能力（`sync-backend-info` 动态下发单输入框表单文案）。
- **私有仓库强制校验**：每次读写前都会确认仓库是私有（`private == true`）且有写权限，公开仓库和敏感凭据路径一律拒绝。
- **增量传输与本地缓存**：推送时按 Git Blob SHA-1 跳过没变的文件（含 `.gitignore`），本地树索引和 Blob 缓存用有界 `LruCache`（32 棵树 / 256 个 Blob），离线也能快速比对。

## 调用协议

所有远端动作都接收 `target`（仓库地址原文）和 `branch`（留空为 `main`）：

| 动作 | 作用 |
| --- | --- |
| `sync-backend-info` | 声明 `remote-sync` 能力，`supports_owner_repo = false` 告诉宿主只画一个仓库输入框 |
| `sync-normalize-target` | 解析 `target`，返回 `owner` / `repo` / `slug` / `remote_url` |
| `sync-plan-merge` | 纯三方哈希比对与冲突摘要，零 HTTP |
| `sync-remote-check` | 校验令牌、仓库存在、私有、分支状态 |
| `sync-remote-fetch` | 取远端分支最新 commit |
| `sync-remote-read-tree` | 读指定 commit 的受管文件树，支持 `cache_only` |
| `sync-remote-commit-push` | Git Data API 原子提交并快进推送，空仓自动初始化 |

## 清单与权限（`plugin.toml`）

- 插件 ID：`tools-git-sync`（版本 `0.0.10`，要求宿主 `>= 0.1.6-rc.1`）
- 槽位：`tools`（多例模块 `default`）
- 最小权限：`http_allow_hosts = ["api.github.com"]`、`storage = true`
- 超时限制：`call_timeout_ms = 60000`
