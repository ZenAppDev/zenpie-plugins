# 技能库（`skills-hub`）

`skills-hub` 是 ZenPie 的独占技能管理插件（`skills` 槽位，`cardinality = "exclusive"`，lazy 启用），运行在桌面端 `zenpie-agent` 中，展示在侧边栏「工具与技能」下。它负责管理本机目录与远程 GitHub 仓库的 `SKILL.md` 技能、提供官方精选与 `skills.sh` 检索、按固定提交发现仓库内的候选技能，并按三维矩阵控制各款 AI 工具可见的技能清单。

## 使用方式

打开技能库页面即可搜索精选推荐或 `skills.sh` 目录、粘贴 GitHub 仓库链接 / 安装命令导入，并对每项技能设置启用状态、目标 AI 工具与加载方式（详见 [`src/lib.rs`](src/lib.rs)）：

- **常驻加载（`static`）**：将完整 `SKILL.md` 与附属文件同步到目标 AI 工具目录，由宿主负责落盘。
- **按需加载（`dynamic`）**：仅向 AI 工具暴露名称与一句话简介，命中后再懒读正文（L2）和附属资源（L3）。

未单独配置分配规则的技能默认对全部已安装 Agent 插件静态可见。空查询或 `source = "curated"` 时直接返回内置精选推荐（[`catalogs/skills-curated.json`](../../catalogs/skills-curated.json)），无需联网等待。

## 限制

- 插件仅具备 `$ZENPIE_SKILLS/**` 的只读路径权限，向各 AI 工具目录写入文件统一由 `zenpie-agent` 宿主执行。
- 刻意不声明 `raw.githubusercontent.com` 权限：原始 `SKILL.md` 正文与附属文件的下载及安全审阅全部由宿主按固定 `commit_sha` 直连完成。
