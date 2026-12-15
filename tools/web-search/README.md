# 联网搜索与正文抓取（`tools-web-search`）

通过 `Slot::Tools` 导出 `web_search` 与 `fetch` 两个标准 MCP 工具，支持 AnySearch、Tavily、Exa、Brave 与自建 SearXNG 多源回退和混合融合，并提供工具目录所需的分类标签、插件描述与双语检索关键词。

## 核心特点

- **多搜索源与混合融合**：支持按优先级依次回退或开启多源 `mix` 融合去重；支持 `allowed_domains` / `blocked_domains` 域名过滤与纵深校验。
- **易失内存缓存与冷却**：搜索结果 LRU 缓存（`mem.search.idx` / `mem.search.c.*`）与无密钥源冷却表（`mem.search.cool`，通过乐观 CAS 并发保护）均存于宿主内存键，零热路径写盘；`web_search` 与 `fetch` 共享同一套无密钥源限流冷却逻辑。
- **安全边界**：`fetch` 拒绝私网/回环地址与非 HTTP(S) 协议，重定向禁止 HTTPS 降级且跨主机剥离鉴权头，正文按上限截断并显式标记。

## 清单与权限（`plugin.toml`）

- 插件 ID：`tools-web-search`（版本 `0.0.6`，要求宿主 `>= 0.0.6`）
- 槽位：`tools`（多例模块 `default`）
- 最小权限：`http_allow_hosts`（AnySearch / Tavily / Exa / Brave 官方域名，自建 SearXNG 域名由用户在设置页放行）与 `storage = true`
- 超时限制：`call_timeout_ms = 60000`
