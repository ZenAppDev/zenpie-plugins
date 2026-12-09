# Codex CLI Adapter (`agent-codex`)

Official ZenPie `agent` plugin for Codex CLI. Runs inside ZenPie Desktop's local `zenpie-agent` Wasm sandbox (`slot = "agent"`, `cardinality = "multi"`, `activation = "lazy"`).

## Detection

Detection uses only the host's read-only `host-local-probe` interface within declared capabilities:

- **Binary probe**: checks `probe_binaries = ["codex"]` via the platform PATH resolver and inspects CLI version metadata.
- **Config probe**: reads only the whitelisted virtual paths under `~/.codex/` and `$WORKSPACE/` to detect existing TOML configuration, skills, and managed-block drift state.

## 4-Dimensional `Plan-Only` Sync

ZenPie Desktop evaluates the active Global or Workspace Profile across four orthogonal dimensions via `agent::plan-sync` (and `agent::plan-unsync` for clean removal):

1. **Models & Routing**: Updates model provider tables and default model/profile entries in `~/.codex/config.toml` (or `$WORKSPACE/.codex/config.toml`) to point to `zenpied` (default `http://127.0.0.1:3625/v1`) with a scoped ZenPie API key.
2. **MCP (Static / Dynamic)**: Registers ZenPie's `[mcp_servers.zenpie]` entry in `config.toml` pointing at `/mcp` or the `zenpied mcp --profile codex` stdio bridge, honoring the per-agent static (full schemas) vs dynamic (lightweight catalog + lazy spawn) toggle.
3. **Skills (Static / Dynamic)**:
   - **Static (`static`)**: Maps enabled skills into `~/.codex/skills/` or `$WORKSPACE/.codex/skills/` via symlinks on macOS/Linux, unprivileged NTFS Junctions on Windows, or SHA-256 tracked managed copies when cross-volume or dialect conversion is required.
   - **Dynamic (`dynamic`)**: Exposes only the compact L1 skill index (name + one-line summary) and loads L2 `SKILL.md` content and L3 assets on demand.
4. **`AGENTS.md` Managed Block**:
   - Web search is an MCP tool (`web_search` / `fetch`) served by ZenPie Core's built-in MCP hub; its visibility follows the MCP assignment matrix, not a separate switch.
   - Instruction snippets are written inside a hash-verified `<!-- zenpie:begin ... sha256="..." -->` ... `<!-- zenpie:end -->` block in `AGENTS.md`, preserving all user-authored rules outside the markers.

## Config Files & Formats

| Virtual Path | Scope | Format | `SyncPlan` Operation | Purpose |
| --- | --- | --- | --- | --- |
| `~/.codex/config.toml` | Global | `toml` | `EditStructured` | Model provider, route profile, and `[mcp_servers.*]` configuration |
| `~/.codex/AGENTS.md` | Global | `markdown` | `EditManagedMarkdown` | Global ZenPie managed instruction block |
| `~/.codex/skills/**` | Global | `markdown` | `SyncSkill` | Global static skill mappings (`SKILL.md` + assets) |
| `$WORKSPACE/AGENTS.md` | Workspace | `markdown` | `EditManagedMarkdown` | Project-level managed instruction block |
| `$WORKSPACE/.codex/**` | Workspace | `toml` / `markdown` | `EditStructured` / `SyncSkill` | Project `config.toml` overrides and workspace-scoped skills |

## Safety & `Plan-Only` Write Guarantee

- **Zero direct disk writes**: `agent-codex` declares `http_allow_hosts = []` and `storage = false`, with read-only probe access only. It emits a structured `SyncPlan` and never touches disk directly.
- **Format-preserving host execution**: The host `zenpie-agent` executor verifies all target paths against `capabilities.agent_paths`, saves a backup snapshot, renders a Diff preview in ZenPie Desktop, and writes atomically via `zenpie-edit` (`toml_edit` preserving TOML comments, table ordering, whitespace, BOM, and line endings) plus the managed-block engine.
- **Drift protection & rollback**: Manual edits inside a managed block or hash-tracked skill copy pause overwrite until resolved, and every applied sync supports one-click rollback or clean unsync.
