# Claude Code Adapter (`agent-claude`)

Official ZenPie `agent` plugin for Claude Code. Runs inside ZenPie Desktop's local `zenpie-agent` Wasm sandbox (`slot = "agent"`, `cardinality = "multi"`, `activation = "lazy"`).

The plugin never writes to disk: it returns a `SyncPlan`, and the host `zenpie-agent` executor re-validates every path against `capabilities.agent_paths`, keeps a backup snapshot, shows a line-level diff, then writes atomically through `zenpie-edit` (comment-, format-, BOM- and line-ending preserving) and the SHA-256 managed-block engine. Manual edits inside a managed block pause the overwrite and are never silently clobbered. The authoritative writable-path and binary-probe list lives in [`agent_paths` / `probe_binaries` in `plugin.toml`](plugin.toml).

## 4-Dimensional `Plan-Only` Sync

ZenPie Desktop passes the user's Global or Workspace Profile to `agent::plan-sync` (and `agent::plan-unsync` on detach) across all four dimensions:

1. **Models**: Updates Claude Code's endpoint and model environment settings in `~/.claude/settings.json` (or `$WORKSPACE/.claude/settings.json`) to route through `zenpie` (default `http://127.0.0.1:3625`) with a scoped ZenPie API key.
2. **MCP (Static / Dynamic)**: Configures ZenPie's `/mcp` HTTP gateway (or `zenpie mcp --profile claude` stdio bridge) in `~/.claude.json` for global scope or `$WORKSPACE/.mcp.json` for workspace scope, respecting per-agent static (full schemas) vs dynamic (progressive catalog + lazy spawn) selection.
3. **Skills (Static / Dynamic)**:
   - **Static (`static`)**: Maps enabled skills into `~/.claude/skills/` or `$WORKSPACE/.claude/skills/` using symlinks on macOS/Linux, unprivileged NTFS Junctions on Windows, or hash-tracked managed copies when cross-volume or dialect conversion is required.
   - **Dynamic (`dynamic`)**: Exposes only the L1 skill index (name + summary) and loads L2 `SKILL.md` instructions and L3 scripts/assets on demand.
4. **`CLAUDE.md` Managed Block**:
   - Web search is an MCP tool (`web_search` / `fetch`) served by the `tools-web-search` plugin via `/mcp`; its visibility follows the MCP assignment matrix, not a separate switch.
   - Managed instruction rules are synced inside a SHA-256 guarded `<!-- zenpie:begin ... sha256="..." -->` ... `<!-- zenpie:end -->` block in `CLAUDE.md`, preserving all handwritten sections outside the markers.

## Quirk

- MCP scope is split across two files: global servers go to `~/.claude.json`, project-scoped ones to `$WORKSPACE/.mcp.json` — both JSONC, never mixed, and `CLAUDE.md` blocks are separate from them.
