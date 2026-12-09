# Claude Code Adapter (`agent-claude`)

Official ZenPie `agent` plugin for Claude Code. Runs inside ZenPie Desktop's local `zenpie-agent` Wasm sandbox (`slot = "agent"`, `cardinality = "multi"`, `activation = "lazy"`).

## Detection

Detection runs strictly through the host's read-only `host-local-probe` interface within declared capabilities:

- **Binary probe**: checks `probe_binaries = ["claude"]` via the platform PATH resolver and collects CLI version metadata.
- **Config probe**: reads only the whitelisted virtual paths under `~/.claude.json`, `~/.claude/`, and `$WORKSPACE/` to determine installation state, synced dimensions, and drift status.

## 4-Dimensional `Plan-Only` Sync

ZenPie Desktop passes the user's Global or Workspace Profile to `agent::plan-sync` (and `agent::plan-unsync` on detach) across all four dimensions:

1. **Models & Routing**: Updates Claude Code's endpoint and model environment settings in `~/.claude/settings.json` (or `$WORKSPACE/.claude/settings.json`) to route through `zenpied` (default `http://127.0.0.1:3625`) with a scoped ZenPie API key.
2. **MCP (Static / Dynamic)**: Configures ZenPie's `/mcp` HTTP gateway (or `zenpied mcp --profile claude` stdio bridge) in `~/.claude.json` for global scope or `$WORKSPACE/.mcp.json` for workspace scope, respecting per-agent static (full schemas) vs dynamic (progressive catalog + lazy spawn) selection.
3. **Skills (Static / Dynamic)**:
   - **Static (`static`)**: Maps enabled skills into `~/.claude/skills/` or `$WORKSPACE/.claude/skills/` using symlinks on macOS/Linux, unprivileged NTFS Junctions on Windows, or hash-tracked managed copies when cross-volume or dialect conversion is required.
   - **Dynamic (`dynamic`)**: Exposes only the L1 skill index (name + summary) and loads L2 `SKILL.md` instructions and L3 scripts/assets on demand.
4. **`CLAUDE.md` Managed Block**:
   - Web search is an MCP tool (`web_search` / `fetch`) served by ZenPie Core's built-in MCP hub; its visibility follows the MCP assignment matrix, not a separate switch.
   - Managed instruction rules are synced inside a SHA-256 guarded `<!-- zenpie:begin ... sha256="..." -->` ... `<!-- zenpie:end -->` block in `CLAUDE.md`, preserving all handwritten sections outside the markers.

## Config Files & Formats

| Virtual Path | Scope | Format | `SyncPlan` Operation | Purpose |
| --- | --- | --- | --- | --- |
| `~/.claude.json` | Global | `jsonc` | `EditStructured` | User-level MCP server registration |
| `~/.claude/settings.json` | Global | `jsonc` | `EditStructured` | Model gateway URL, scoped key, and runtime settings |
| `~/.claude/CLAUDE.md` | Global | `markdown` | `EditManagedMarkdown` | Global ZenPie managed instruction block |
| `~/.claude/skills/**` | Global | `markdown` | `SyncSkill` | Global static skill mappings (`SKILL.md` + assets) |
| `$WORKSPACE/.mcp.json` | Workspace | `jsonc` | `EditStructured` | Project-level MCP server registration |
| `$WORKSPACE/CLAUDE.md` | Workspace | `markdown` | `EditManagedMarkdown` | Project-level managed instruction block |
| `$WORKSPACE/.claude/**` | Workspace | `jsonc` / `markdown` | `EditStructured` / `SyncSkill` | Workspace settings overrides and project-scoped skills |

## Safety & `Plan-Only` Write Guarantee

- **Zero direct disk writes**: `agent-claude` declares `http_allow_hosts = []` and `storage = false`, with read-only probe privileges only. It outputs a structured `SyncPlan` and never mutates the filesystem itself.
- **Format-preserving host execution**: The host `zenpie-agent` executor verifies every path against `capabilities.agent_paths`, captures a backup snapshot, presents a line-level Diff for confirmation, and writes atomically via `zenpie-edit` (preserving JSONC comments, formatting, BOM, and line endings) and the managed-block engine.
- **Drift protection & rollback**: Any manual modification inside a `<!-- zenpie:begin/end -->` block or managed skill copy pauses overwrite and prompts for explicit resolution; prior snapshots remain one-click restorable.
