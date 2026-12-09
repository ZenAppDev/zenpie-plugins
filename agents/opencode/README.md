# OpenCode Adapter (`agent-opencode`)

Official ZenPie `agent` plugin for [OpenCode](https://opencode.ai/) (V2 native schema: `https://opencode.ai/config.json`). Runs inside ZenPie Desktop's local `zenpie-agent` Wasm sandbox (`slot = "agent"`, `cardinality = "multi"`, `activation = "lazy"`).

## Detection

This plugin never executes shell commands or scans arbitrary directories. Detection uses only the host's read-only `host-local-probe` interface within declared capabilities:

- **Binary probe**: checks `probe_binaries = ["opencode"]` via the platform PATH resolver (Login Shell PATH on macOS, `PATHEXT` lookup on Windows, standard PATH on Linux) and inspects version metadata.
- **Config probe**: checks read-only presence and managed-block status across the whitelisted virtual paths under `~/.config/opencode/` (OpenCode's default global config directory on macOS, Linux, and Windows) and `$WORKSPACE/`.

## 4-Dimensional `Plan-Only` Sync

ZenPie Desktop composes a Global or Workspace Profile across four orthogonal dimensions (`sync_models`, `sync_mcp`, skills, `AGENTS.md`) and ownership modes (`merge` or `full_takeover`), passing the desired state to `agent::plan-sync` (and `agent::plan-unsync` for clean detach):

1. **Models & Routing**: Configures `providers.zenpie` and top-level default `"model": "zenpie/<first_model>"` (with `#<effort>` suffix when `reasoning_effort` is configured) in `opencode.json` using OpenCode V2's built-in `"package": "@opencode/ai/providers/openai-compatible"`, `settings.baseURL` targeting `zenpied` (default `http://127.0.0.1:3625/v1`), optional `settings.apiKey`, `compatibility.supportsPromptCacheKey = true`, and V2 `Config.ModelEncoded` descriptors (`name`, `capabilities` including optional `reasoning.effort`, optional `limit.context`/`limit.output`, and V2 `variants` entries) in `models`. Any legacy OpenCode V1 `provider.zenpie` key from older adapter releases is cleaned up automatically.
2. **MCP (Static / Dynamic)**: Registers `mcp.servers.zenpie` (`"type": "remote"`, `"url": "<base>/mcp"`, `"oauth": false`, and optional `headers.Authorization`) in `opencode.json`. Setting `"oauth": false` prevents OpenCode V2 from triggering OAuth auto-discovery against ZenPie's local/Bearer gateway, and any legacy V1 `mcp.zenpie` key is cleaned up automatically. Tool exposure (static full schemas vs. dynamic discovery) is governed server-side by ZenPie Core's built-in MCP hub.
3. **Skills (Static / Dynamic)**:
   - **Static (`static`)**: Maps enabled skills into `~/.config/opencode/skills/` or `$WORKSPACE/.opencode/skills/` via hash-tracked managed copies (`SKILL.md` + supporting assets).
   - **Dynamic (`dynamic`)**: Exposes only a compact L1 index (skill name + trigger summary) and loads L2 `SKILL.md` bodies and L3 assets on demand through ZenPie's `/mcp` skills bridge.
4. **`AGENTS.md` Managed Block**:
   - Web search is an MCP tool (`web_search` / `fetch`) served by ZenPie Core's built-in MCP hub; its visibility follows the MCP assignment matrix, not a separate switch.
   - Instruction snippets are rendered inside a hash-guarded `<!-- zenpie:begin ... sha256="..." -->` ... `<!-- zenpie:end -->` block in `AGENTS.md`, leaving all handwritten content untouched.

## Config Files & Formats

| Virtual Path | Scope | Format | `SyncPlan` Operation | Purpose |
| --- | --- | --- | --- | --- |
| `~/.config/opencode/opencode.json` | Global | `jsonc` | `EditStructured` | OpenCode V2 `providers.zenpie` and `mcp.servers.zenpie` entries |
| `~/.config/opencode/AGENTS.md` | Global | `markdown` | `EditManagedMarkdown` | Global ZenPie managed instruction block |
| `~/.config/opencode/skills/**` | Global | `markdown` | `SyncSkill` | Global static skill mappings (`SKILL.md` + assets) |
| `$WORKSPACE/opencode.json` | Workspace | `jsonc` | `EditStructured` | Project-level OpenCode V2 model and MCP overrides |
| `$WORKSPACE/AGENTS.md` | Workspace | `markdown` | `EditManagedMarkdown` | Project-level managed instruction block |
| `$WORKSPACE/.opencode/**` | Workspace | `jsonc` / `markdown` | `SyncSkill` / `ManageOwnedFile` | Project-scoped skills and ZenPie-owned adapter assets |

## Safety & `Plan-Only` Write Guarantee

- **Zero direct disk writes**: `agent-opencode` runs with `http_allow_hosts = []`, `storage = false`, and read-only probe access only. It returns a declarative `SyncPlan` and cannot write to disk.
- **Format-preserving host execution**: The host `zenpie-agent` executor re-validates every path against `capabilities.agent_paths`, creates an automatic backup snapshot, displays an interactive Diff preview in ZenPie Desktop, and applies changes atomically through `zenpie-edit` (preserving JSONC comments, indentation, BOM, and LF/CRLF line endings) and the SHA-256 managed-block engine.
- **Drift protection & rollback**: Manual edits inside a `<!-- zenpie:begin/end -->` block or hash-tracked skill copy trigger drift detection before overwriting, and every sync can be rolled back or cleanly unsynced in one click.
