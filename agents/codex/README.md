# Codex CLI Adapter (`agent-codex`)

Official ZenPie `agent` plugin for Codex CLI. Runs inside ZenPie Desktop's local `zenpie-agent` Wasm sandbox (`slot = "agent"`, `cardinality = "multi"`, `activation = "lazy"`).

The plugin never writes to disk: it returns a `SyncPlan`, and the host `zenpie-agent` executor re-validates every path against `capabilities.agent_paths`, keeps a backup snapshot, shows a line-level diff, then writes atomically through `zenpie-edit` (comment-, format-, BOM- and line-ending preserving) and the SHA-256 managed-block engine. Manual edits inside a managed block pause the overwrite and are never silently clobbered. The authoritative writable-path and binary-probe list lives in [`agent_paths` / `probe_binaries` in `plugin.toml`](plugin.toml).

## 4-Dimensional `Plan-Only` Sync

ZenPie Desktop evaluates the active Global or Workspace Profile across four orthogonal dimensions via `agent::plan-sync` (and `agent::plan-unsync` for clean removal):

1. **Models & Routing**: Updates model provider tables and default model/profile entries in `~/.codex/config.toml` (or `$WORKSPACE/.codex/config.toml`) to point to `zenpie` (default `http://127.0.0.1:3625/v1`) with a scoped ZenPie API key.
2. **MCP (Static / Dynamic)**: Registers ZenPie's `[mcp_servers.zenpie]` entry in `config.toml` pointing at `/mcp` or the `zenpie mcp --profile codex` stdio bridge, honoring the per-agent static (full schemas) vs dynamic (lightweight catalog + lazy spawn) toggle.
3. **Skills (Static / Dynamic)**:
   - **Static (`static`)**: Maps enabled skills into `~/.codex/skills/` or `$WORKSPACE/.codex/skills/` via symlinks on macOS/Linux, unprivileged NTFS Junctions on Windows, or SHA-256 tracked managed copies when cross-volume or dialect conversion is required.
   - **Dynamic (`dynamic`)**: Exposes only the compact L1 skill index (name + one-line summary) and loads L2 `SKILL.md` content and L3 assets on demand.
4. **`AGENTS.md` Managed Block**:
   - Web search is an MCP tool (`web_search` / `fetch`) served by ZenPie Core's built-in MCP hub; its visibility follows the MCP assignment matrix, not a separate switch.
   - Instruction snippets are written inside a hash-verified `<!-- zenpie:begin ... sha256="..." -->` ... `<!-- zenpie:end -->` block in `AGENTS.md`, preserving all user-authored rules outside the markers.

## Quirk

- Every dimension is TOML: model provider tables, `[mcp_servers.zenpie]`, and skills all live under `~/.codex/config.toml` / `$WORKSPACE/.codex/config.toml`, so edits must preserve table ordering, comments, and whitespace (`toml_edit`).
