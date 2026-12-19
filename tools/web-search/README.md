# 联网搜索与正文抓取（`tools-web-search`）

通过 `Slot::Tools` 导出 `web_search` 与 `fetch` 两个标准 MCP 工具，搜索源与 Magpie 对齐：AnySearch、Tavily、Brave Search、Exa、Firecrawl、You.com（可匿名免费）、DeepSeek、Ollama、豆包搜索（火山引擎）、元宝搜索（腾讯云）、TinyFish、Jina、Context.dev（可匿名）与自建 SearXNG，按启用顺序自动回退或开启多源 `mix` 融合去重。

## 核心特点

- **多搜索源与混合融合**：支持按优先级依次回退或开启多源 `mix` 融合去重；支持 `allowed_domains` / `blocked_domains` 域名过滤与纵深校验，不支持原生域名过滤的源降级为 `site:` / `-site:` 查询语法。
- **厂商协议细节**：请求格式、认证头与响应解析按 Magpie 对齐；DeepSeek 查询截断到 128 字符、豆包搜索截断到 100 字符且只要网页结果、Context.dev 截断到 500 字符，元宝搜索 `Cnt` 按 10 的倍数取最小覆盖值，豆包/元宝的 200 响应体错误码会映射为有效 HTTP 状态参与密钥冷却与回退。
- **易失内存缓存、冷却与调用遥测**：搜索结果 LRU 缓存（`mem.search.idx` / `mem.search.c.*`）、无密钥源冷却表（`mem.search.cool`）与最近调用统计（`mem.search.calls`）均存于宿主内存键，零热路径写盘；`web_search` 与 `fetch` 共享冷却逻辑，并通过 `_meta["zenpie/telemetry"]` 回传命中来源、是否命中缓存、调用方（`agent` / `caller_key_id`）及调用方式（`emulated` / `mcp`）。
- **安全边界**：`fetch` 拒绝私网/回环地址与非 HTTP(S) 协议，重定向禁止 HTTPS 降级且跨主机剥离鉴权头，正文按上限截断并显式标记。

## 清单与权限（`plugin.toml`）

- 插件 ID：`tools-web-search`（版本 `0.0.8`，要求宿主 `>= 0.0.6`）
- 槽位：`tools`（多例模块 `default`）
- 最小权限：`http_allow_hosts`（各官方搜索 API 域名，自建 SearXNG 与自定义接口域名由用户在设置页放行）与 `storage = true`
- 超时限制：`call_timeout_ms = 60000`

## 正文抓取（`fetch`）

`fetch` 只使用声明支持 extract 的源：AnySearch、Tavily、Exa；其余搜索源只参与 `web_search`。规则在 [`src/providers.rs`](src/providers.rs)。
