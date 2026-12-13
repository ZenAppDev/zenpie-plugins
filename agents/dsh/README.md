# Dsh Agent Adapter (`agent-dsh`)

Official ZenPie `agent` plugin for Dsh. Runs inside ZenPie Desktop's local `zenpie-agent` Wasm sandbox (`slot = "agent"`, `cardinality = "multi"`, `activation = "lazy"`).

The plugin never writes to disk: it returns a `SyncPlan`, and the host `zenpie-agent` executor re-validates every path against `capabilities.agent_paths`, keeps a backup snapshot, shows a line-level diff, then writes atomically through `zenpie-edit` (comment-, format-, BOM- and line-ending preserving) and the SHA-256 managed-block engine. Manual edits inside a managed block pause the overwrite and are never silently clobbered. The authoritative writable-path and binary-probe list lives in [`agent_paths` / `probe_binaries` in `plugin.toml`](plugin.toml).

## 4-Dimensional `Plan-Only` Sync

ZenPie Desktop evaluates the user's Global or Workspace Profile across four dimensions via `agent::plan-sync` (and `agent::plan-unsync` for clean removal):

1. **Models & Routing**: Updates provider endpoint, scoped ZenPie API key, and route-group model entries in `$CONFIG_DIR/dsh/config.toml` (or legacy `~/.dsh/config.toml`) to point at `zenpie` (default `http://127.0.0.1:3625/v1`).
2. **MCP (Static / Dynamic)**: Registers ZenPie's `/mcp` gateway or `zenpie mcp --profile dsh` stdio bridge inside `config.toml`, honoring per-agent static (full schemas) or dynamic (catalog discovery + lazy start) exposure.
3. **Skills (Static / Dynamic)**:
   - **Static (`static`)**: Maps enabled skills into `$CONFIG_DIR/dsh/skills/` (or `~/.dsh/skills/`) using symlinks on macOS/Linux, unprivileged NTFS Junctions on Windows, or SHA-256 tracked managed copies when cross-volume or dialect conversion is required.
   - **Dynamic (`dynamic`)**: Exposes only the compact L1 skill index (name + trigger summary) and loads L2 `SKILL.md` bodies and L3 assets on demand.
4. **`AGENTS.md` Managed Block**:
   - Web search is an MCP tool (`web_search` / `fetch`) served by ZenPie Core's built-in MCP hub; its visibility follows the MCP assignment matrix, not a separate switch.
   - Managed instruction rules are synced inside a SHA-256 guarded `<!-- zenpie:begin ... sha256="..." -->` ... `<!-- zenpie:end -->` block in `AGENTS.md`, keeping all user-written sections outside the markers intact.

## Quirk

- `$CONFIG_DIR/dsh/config.toml` is the current global path; the older `~/.dsh/**` layout is still detected as a fallback and cleaned up when present.
