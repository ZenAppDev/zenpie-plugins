# GitHub 私有仓库同步（`tools-git-sync`）

`tools-git-sync` 是 ZenPie 的工具槽位插件（`tools` 多例，lazy 启用），运行在 `zenpie` 里。它通过 GitHub 的 HTTPS 接口（`https://api.github.com`）把 ZenPie 配置同步到你自己的私有仓库，不需要本机装 Git，也不需要配置 SSH 密钥，在 Windows 上尤其省事。

## 怎么用

在设置里填三样东西：GitHub 用户名或组织名、私有仓库名、个人访问令牌（PAT）。仓库地址也可以直接粘贴，插件会识别 `owner/repo`、`https://github.com/owner/repo` 和 `git@github.com:owner/repo.git` 这几种写法并整理成统一格式。

推荐用 GitHub 的 Fine-grained Personal Access Token，只授权目标私有仓库，权限给 Contents 的读写即可。用经典 PAT 时，需要勾选 `repo` 权限。令牌由宿主保存，插件只在每次同步时从宿主拿到它。

插件的动作名（规范化地址、三方比对、远端检查、读取、推送等）定义在 [`src/lib.rs`](src/lib.rs) 开头的注释中。

## 同步规则

- 同步前插件先比较三份状态：上次同步时的远端内容、本次要同步的本地内容、当前远端内容，然后算出要推哪些文件。本地和远端都改过同一文件时，按你设置的策略处理，默认是较新的一方胜出。
- 每次连接、拉取和推送前，插件都检查目标仓库是私有仓库（`private: true`）。如果是公开仓库，同步拒绝执行。这样令牌即使填错，也不会把配置推到公开仓库里。
- 新建的空私有仓库会自动初始化并写入第一批文件。没有变化的文件直接复用远端已有的内容，不重复上传。
- 网络设置（代理等）沿用 ZenPie 的全局网络设置，定义在主仓的 `~/.zenpie/config/network.toml` 中（见主仓 `crates/zenpie-api/src/lib.rs`），插件不另配代理。远端文件的清单和内容会缓存在插件存储里，断网时插件仍能拿缓存做状态比对。
