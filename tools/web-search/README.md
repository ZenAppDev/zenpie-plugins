# tools-web-search

Official ZenPie `tools` plugin reflecting `web_search` and `fetch` into `/mcp` via the standard `Slot::Tools` contract.

- **Tools**:
  - `web_search`: multi-source web search with automatic failover, optional multi-source mix/dedup, domain filtering (`allowed_domains` / `blocked_domains`), status-code cooldowns, and bounded LRU cache.
  - `fetch`: readable page content extraction through extract-capable providers (`AnySearch`, `Tavily`, `Exa`) with SSRF and cross-origin redirect protection.
- **Supported sources**: `anysearch` (supports anonymous fallback), `tavily`, `exa`, `brave`, `searxng` (self-hosted via granted hosts).
- **UI**: Exposes a full `zenpie-decl` `ConfigSchema` (`PageLayout::FormSettings`, conditional `visible_when` per source, encrypted `FieldKind::Secret` KeyPools, and `FieldKind::AllowHosts`) so ZenPie Desktop needs zero hardcoded search specs. Flat UI toggles take precedence over stale legacy `sources`, and empty `sources: []` falls back cleanly to `search.sources` or flat switches.
