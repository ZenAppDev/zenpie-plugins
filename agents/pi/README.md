# Pi Agent Adapter (`agent-pi`)

Official ZenPie `agent` plugin for Pi Agent. Runs inside ZenPie Desktop's local `zenpie-agent` Wasm sandbox (`slot = "agent"`, `cardinality = "multi"`, `activation = "lazy"`).

## Detection

Detection relies solely on the host's read-only `host-local-probe` interface within declared capabilities:

- **Binary probe**: checks `probe_binaries = ["pi"]` through the platform PATH resolver and reads CLI version info.
- **Config probe**: inspects only the whitelisted virtual paths under `~/.pi/agent/` and `$WORKSPACE/` to detect installation status, active sync dimensions, and configuration drift.

## 4-Dimensional `Plan-Only` Sync

ZenPie Desktop builds a Global or Workspace Profile across four dimensions and invokes `agent::plan-sync` (or `agent::plan-unsync` when disconnecting):

1. **Models & Routing**: Syncs custom provider and model definitions into `~/.pi/agent/models.json` and selects the default model/provider in `~/.pi/agent/settings.json` (or `$WORKSPACE/.pi/settings.json`), targeting `zenpied` (default `http://127.0.0.1:3625/v1`) with a scoped API key.
2. **MCP (Static / Dynamic)**: Configures ZenPie's `/mcp` gateway or `zenpied mcp --profile pi` stdio bridge inside Pi settings/extensions config, honoring per-agent static (full schemas) or dynamic (on-demand discovery + lazy start) mode.
3. **Skills (Static / Dynamic)**:
   - **Static (`static`)**: Maps enabled skills into `~/.pi/agent/skills/` or `$WORKSPACE/.pi/skills/` via symlinks on macOS/Linux, unprivileged NTFS Junctions on Windows, or hash-tracked managed copies when cross-volume or dialect conversion is needed.
   - **Dynamic (`dynamic`)**: Exposes only the lightweight L1 skill index (name + trigger summary) and loads L2 `SKILL.md` bodies and L3 assets on demand.
4. **`AGENTS.md` Managed Block**:
   - Web search is an MCP tool (`web_search` / `fetch`) served by `mcp-hub`; its visibility follows the MCP assignment matrix, not a separate switch.
   - Instruction snippets are placed inside a SHA-256 guarded `<!-- zenpie:begin ... sha256="..." -->` ... `<!-- zenpie:end -->` block in `AGENTS.md`, preserving all handwritten instructions outside the block.

## Config Files & Formats

| Virtual Path | Scope | Format | `SyncPlan` Operation | Purpose |
| --- | --- | --- | --- | --- |
| `~/.pi/agent/settings.json` | Global | `jsonc` | `EditStructured` | Active provider selection, runtime options, and MCP bridge settings |
| `~/.pi/agent/models.json` | Global | `jsonc` | `EditStructured` | ZenPie gateway provider base URL, scoped key, and model catalog |
| `~/.pi/agent/AGENTS.md` | Global | `markdown` | `EditManagedMarkdown` | Global ZenPie managed instruction block |
| `~/.pi/agent/skills/**` | Global | `markdown` | `SyncSkill` | Global static skill mappings (`SKILL.md` + assets) |
| `$WORKSPACE/.pi/**` | Workspace | `jsonc` / `markdown` | `EditStructured` / `SyncSkill` | Project settings overrides and workspace-scoped skills |
| `$WORKSPACE/AGENTS.md` | Workspace | `markdown` | `EditManagedMarkdown` | Project-level managed instruction block |

## Safety & `Plan-Only` Write Guarantee

- **Zero direct disk writes**: `agent-pi` runs with `http_allow_hosts = []`, `storage = false`, and read-only probe access only. It returns a declarative `SyncPlan` and never performs disk writes itself.
- **Format-preserving host execution**: The host `zenpie-agent` executor checks every path against `capabilities.agent_paths`, saves a backup snapshot, displays a Diff preview in ZenPie Desktop, and writes atomically through `zenpie-edit` (preserving JSONC comments, indentation, BOM, and LF/CRLF endings) and the managed-block engine.
- **Drift protection & rollback**: Manual changes inside a `<!-- zenpie:begin/end -->` block or hash-tracked skill copy pause automatic overwrite until confirmed, with one-click rollback and clean unsync.
