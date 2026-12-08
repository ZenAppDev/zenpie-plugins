# OpenCode Adapter (`agent-opencode`)

Official ZenPie `agent` plugin for [OpenCode](https://opencode.ai/). Runs inside ZenPie Desktop's local `zenpie-agent` Wasm sandbox (`slot = "agent"`, `cardinality = "multi"`, `activation = "lazy"`).

## Detection

This plugin never executes shell commands or scans arbitrary directories. Detection uses only the host's read-only `host-local-probe` interface within declared capabilities:

- **Binary probe**: checks `probe_binaries = ["opencode"]` via the platform PATH resolver (Login Shell PATH on macOS, `PATHEXT` lookup on Windows, standard PATH on Linux) and inspects version metadata.
- **Config probe**: checks read-only presence and managed-block status across the whitelisted virtual paths under `$CONFIG_DIR/opencode/` and `$WORKSPACE/`.

## 4-Dimensional `Plan-Only` Sync

ZenPie Desktop composes a Global or Workspace Profile across four orthogonal dimensions and passes the desired state to `agent::plan-sync` (and `agent::plan-unsync` for clean detach):

1. **Models & Routing**: Configures OpenCode's custom provider entry in `opencode.json` to target the active `zenpied` inference endpoint (default `http://127.0.0.1:3625/v1`) using a scoped API key and the selected route group.
2. **MCP (Static / Dynamic)**: Registers ZenPie's `/mcp` gateway endpoint (or `zenpied mcp --profile opencode` stdio bridge when requested) in `opencode.json`. Tool exposure respects the per-agent static (full schemas) or dynamic (lightweight catalog + lazy spawn) mode selected in ZenPie Desktop.
3. **Skills (Static / Dynamic)**:
   - **Static (`static`)**: Maps enabled skills into `$CONFIG_DIR/opencode/skills/` or `$WORKSPACE/.opencode/skills/` via cross-platform directory mapping (symlink on macOS/Linux, unprivileged NTFS Junction on Windows, or hash-tracked managed copies when cross-volume or dialect conversion is needed).
   - **Dynamic (`dynamic`)**: Exposes only a compact L1 index (skill name + trigger summary) and loads L2 `SKILL.md` bodies and L3 assets on demand through ZenPie's skills bridge.
4. **`AGENTS.md` Managed Block**:
   - Web search is an MCP tool (`web_search` / `fetch`) served by `mcp-hub`; its visibility follows the MCP assignment matrix, not a separate switch.
   - Instruction snippets are rendered inside a hash-guarded `<!-- zenpie:begin ... sha256="..." -->` ... `<!-- zenpie:end -->` block in `AGENTS.md`, leaving all handwritten content untouched.

## Config Files & Formats

| Virtual Path | Scope | Format | `SyncPlan` Operation | Purpose |
| --- | --- | --- | --- | --- |
| `$CONFIG_DIR/opencode/opencode.json` | Global | `jsonc` | `EditStructured` | Model provider, route group, and MCP server entries |
| `$CONFIG_DIR/opencode/AGENTS.md` | Global | `markdown` | `EditManagedMarkdown` | Global ZenPie managed instruction block |
| `$CONFIG_DIR/opencode/skills/**` | Global | `markdown` | `SyncSkill` | Global static skill mappings (`SKILL.md` + assets) |
| `$WORKSPACE/opencode.json` | Workspace | `jsonc` | `EditStructured` | Project-level model and MCP overrides |
| `$WORKSPACE/AGENTS.md` | Workspace | `markdown` | `EditManagedMarkdown` | Project-level managed instruction block |
| `$WORKSPACE/.opencode/**` | Workspace | `jsonc` / `markdown` | `SyncSkill` / `ManageOwnedFile` | Project-scoped skills and ZenPie-owned adapter assets |

## Safety & `Plan-Only` Write Guarantee

- **Zero direct disk writes**: `agent-opencode` runs with `http_allow_hosts = []`, `storage = false`, and read-only probe access only. It returns a declarative `SyncPlan` and cannot write to disk.
- **Format-preserving host execution**: The host `zenpie-agent` executor re-validates every path against `capabilities.agent_paths`, creates an automatic backup snapshot, displays an interactive Diff preview in ZenPie Desktop, and applies changes atomically through `zenpie-edit` (preserving JSONC comments, indentation, BOM, and LF/CRLF line endings) and the SHA-256 managed-block engine.
- **Drift protection & rollback**: Manual edits inside a `<!-- zenpie:begin/end -->` block or hash-tracked skill copy trigger drift detection before overwriting, and every sync can be rolled back or cleanly unsynced in one click.
