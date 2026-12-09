# Dsh Agent Adapter (`agent-dsh`)

Official ZenPie `agent` plugin for Dsh. Runs inside ZenPie Desktop's local `zenpie-agent` Wasm sandbox (`slot = "agent"`, `cardinality = "multi"`, `activation = "lazy"`).

## Detection

Detection runs strictly through the host's read-only `host-local-probe` interface within declared capabilities:

- **Binary probe**: checks `probe_binaries = ["dsh"]` via the platform PATH resolver and inspects CLI version metadata.
- **Config probe**: reads only the whitelisted virtual paths under `$CONFIG_DIR/dsh/`, `~/.dsh/`, and `$WORKSPACE/AGENTS.md` to determine installation state, synced dimensions, and drift status.

## 4-Dimensional `Plan-Only` Sync

ZenPie Desktop evaluates the user's Global or Workspace Profile across four dimensions via `agent::plan-sync` (and `agent::plan-unsync` for clean removal):

1. **Models & Routing**: Updates provider endpoint, scoped ZenPie API key, and route-group model entries in `$CONFIG_DIR/dsh/config.toml` (or legacy `~/.dsh/config.toml`) to point at `zenpied` (default `http://127.0.0.1:3625/v1`).
2. **MCP (Static / Dynamic)**: Registers ZenPie's `/mcp` gateway or `zenpied mcp --profile dsh` stdio bridge inside `config.toml`, honoring per-agent static (full schemas) or dynamic (catalog discovery + lazy start) exposure.
3. **Skills (Static / Dynamic)**:
   - **Static (`static`)**: Maps enabled skills into `$CONFIG_DIR/dsh/skills/` (or `~/.dsh/skills/`) using symlinks on macOS/Linux, unprivileged NTFS Junctions on Windows, or SHA-256 tracked managed copies when cross-volume or dialect conversion is required.
   - **Dynamic (`dynamic`)**: Exposes only the compact L1 skill index (name + trigger summary) and loads L2 `SKILL.md` bodies and L3 assets on demand.
4. **`AGENTS.md` Managed Block**:
   - Web search is an MCP tool (`web_search` / `fetch`) served by ZenPie Core's built-in MCP hub; its visibility follows the MCP assignment matrix, not a separate switch.
   - Managed instruction rules are synced inside a SHA-256 guarded `<!-- zenpie:begin ... sha256="..." -->` ... `<!-- zenpie:end -->` block in `AGENTS.md`, keeping all user-written sections outside the markers intact.

## Config Files & Formats

| Virtual Path | Scope | Format | `SyncPlan` Operation | Purpose |
| --- | --- | --- | --- | --- |
| `$CONFIG_DIR/dsh/config.toml` | Global | `toml` | `EditStructured` | Model provider, route group, and MCP server configuration |
| `$CONFIG_DIR/dsh/AGENTS.md` | Global | `markdown` | `EditManagedMarkdown` | Global ZenPie managed instruction block |
| `$CONFIG_DIR/dsh/skills/**` | Global | `markdown` | `SyncSkill` | Global static skill mappings (`SKILL.md` + assets) |
| `~/.dsh/**` | Global (fallback) | `toml` / `markdown` | `EditStructured` / `SyncSkill` | Legacy home-directory config and skills layout when present |
| `$WORKSPACE/AGENTS.md` | Workspace | `markdown` | `EditManagedMarkdown` | Project-level managed instruction block |

## Safety & `Plan-Only` Write Guarantee

- **Zero direct disk writes**: `agent-dsh` declares `http_allow_hosts = []` and `storage = false`, with read-only probe access only. It produces a structured `SyncPlan` and cannot write to disk itself.
- **Format-preserving host execution**: The host `zenpie-agent` executor verifies every path against `capabilities.agent_paths`, saves a backup snapshot, presents an interactive Diff preview in ZenPie Desktop, and applies edits atomically via `zenpie-edit` (`toml_edit` preserving comments, formatting, BOM, and line endings) and the managed-block engine.
- **Drift protection & rollback**: Manual changes inside a `<!-- zenpie:begin/end -->` block or managed skill copy trigger drift warnings before overwriting, and every sync supports one-click rollback or clean unsync.
