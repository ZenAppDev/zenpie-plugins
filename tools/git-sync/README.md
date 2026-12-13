# tools-git-sync

通过纯 Rust Core Wasm 与 GitHub REST API（`https://api.github.com`）实现 ZenPie 跨设备私有仓库配置同步，彻底告别本机 `git` CLI、SSH 密钥配置与 Windows 下 MSYS2 / DLL 缺失报错。

## 核心能力

- **极简仓库绑定**：只需填写 GitHub 用户名、私有仓库名与个人访问令牌（PAT），也兼容粘贴 `owner/repo`、`https://github.com/owner/repo` 或 `git@github.com:owner/repo.git`（通过 `sync-normalize-target` 规范化）。
- **纯哈希三方合并规划**：通过 `sync-plan-merge` 在插件侧执行纯 SHA-256 三方差异比对与 `latest_wins` 自动裁决，不接触任何明文配置或加密凭据。
- **强制私有仓库守卫**：每次连接检查、拉取与推送都会核验仓库的 `private: true` 标志，严禁绑定公开仓库。
- **空仓自动初始化与原子提交**：新建的空私有仓库自动初始化 `.gitignore` 并通过 GitHub Git Data API 一次性原子提交全部同步文件；未变更文件自动复用已有 Git Blob SHA-1，减少网络请求。
- **离线缓存与零代理配置**：自动继承 ZenPie 全局网络/代理设置（`config/network.toml`），并将远端树与文件内容缓存到插件隔离 KV 存储（`storage`）中，实现瞬时离线状态比对。

## 权限声明（最小权限）

- `http_allow_hosts = ["api.github.com"]`：仅允许通过 HTTPS 访问 GitHub 官方 REST API。
- `storage = true`：用于缓存只读 Git 对象与树索引，加速增量同步和离线状态展示。
- 无本地文件写入权限、无子进程派生权限。

## Token 权限要求

推荐使用 GitHub Fine-grained Personal Access Token，并仅授予目标私有同步仓库的 **Contents: Read and write** 权限（或 Classic PAT 勾选 `repo` 权限）。
