# Zed Editor Adapter (`agent-zed`)

Official ZenPie `agent` plugin for [Zed Editor](https://zed.dev/). Runs inside ZenPie Desktop's local `zenpie-agent` Wasm sandbox (`slot = "agent"`, `cardinality = "multi"`, `activation = "lazy"`).

## Detection

Detection uses only the host's read-only `host-local-probe` interface within declared capabilities:

- **Binary probe**: checks `probe_binaries = ["zed"]` via the platform PATH resolver and collects editor CLI version metadata.
- **Config probe**: reads only the whitelisted virtual paths under `$CONFIG_DIR/zed/` and `$WORKSPACE/` to inspect Zed settings, prompt files, workspace rules, and drift state.

## 4-Dimensional `Plan-Only` Sync

ZenPie Desktop builds a Global or Workspace Profile across four orthogonal dimensions (`sync_models`, `sync_mcp`, skills, `AGENTS.md`) and ownership modes (`merge` or `full_takeover`), passing it to `agent::plan-sync` (and `agent::plan-unsync` for clean detach):

1. **Models & Routing**: Configures Zed's `language_models.openai_compatible.ZenPie` block (with rich `available_models` metadata: `display_name`, `max_output_tokens`, `capabilities`) and `agent.default_model` inside `$CONFIG_DIR/zed/settings.json` (or `$WORKSPACE/.zed/settings.json`) to route requests through `zenpied` (default `http://127.0.0.1:3625/v1`). ZenPie Desktop pairs this with OS keychain credential synchronization so Zed recognizes the ZenPie provider as authenticated across Windows, macOS, and Linux.
2. **MCP (Static / Dynamic)**: Registers ZenPie under `context_servers` in `settings.json` using `/mcp` or the `zenpied mcp --profile zed` stdio bridge, honoring the per-agent static (full tool schemas) vs dynamic (progressive catalog + lazy spawn) toggle.
3. **Skills & Prompts (Static / Dynamic)**:
   - **Static (`static`)**: Syncs enabled skills as managed prompt documents under `$CONFIG_DIR/zed/prompts/` (using hash-tracked managed files or platform directory mapping where applicable).
   - **Dynamic (`dynamic`)**: Exposes only the compact L1 skill index (name + trigger summary) and loads L2 `SKILL.md` content and L3 assets on demand via the MCP/skills bridge.
4. **`.rules` / `AGENTS.md` Managed Blocks**:
   - Web search is an MCP tool (`web_search` / `fetch`) served by ZenPie Core's built-in MCP hub; its visibility follows the MCP assignment matrix, not a separate switch.
   - Managed instruction rules are written inside a SHA-256 guarded `<!-- zenpie:begin ... sha256="..." -->` ... `<!-- zenpie:end -->` block in `$CONFIG_DIR/zed/AGENTS.md` (Global), `$WORKSPACE/.rules`, and/or `$WORKSPACE/AGENTS.md` (and prompt library entries under `$CONFIG_DIR/zed/prompts/**`), leaving handwritten text untouched in `merge` mode (or taking full ownership in `full_takeover` mode).

## Config Files & Formats

| Virtual Path | Scope | Format | `SyncPlan` Operation | Purpose |
| --- | --- | --- | --- | --- |
| `$CONFIG_DIR/zed/settings.json` | Global | `jsonc` | `EditStructured` | `language_models`, `agent.default_model`, and `context_servers` (MCP) configuration |
| `$CONFIG_DIR/zed/AGENTS.md` | Global | `markdown` | `EditManagedMarkdown` | Global ZenPie managed instruction block (`%APPDATA%\Zed\AGENTS.md` on Windows, `~/.config/zed/AGENTS.md` on macOS/Linux) |
| `$CONFIG_DIR/zed/prompts/**` | Global | `markdown` | `SyncSkill` / `ManageOwnedFile` | Managed prompt and skill entries synced for Zed Agent |
| `$WORKSPACE/.zed/settings.json` | Workspace | `jsonc` | `EditStructured` | Project-level model and `context_servers` overrides |
| `$WORKSPACE/.rules` | Workspace | `markdown` | `EditManagedMarkdown` | Project-level Zed rules file with ZenPie managed block |
| `$WORKSPACE/AGENTS.md` | Workspace | `markdown` | `EditManagedMarkdown` | Project-level cross-agent instructions with ZenPie managed block |

## Safety & `Plan-Only` Write Guarantee

- **Zero direct disk writes**: `agent-zed` runs with `http_allow_hosts = []`, `storage = false`, and read-only probe privileges only. It emits a declarative `SyncPlan` and never mutates disk directly.
- **Format-preserving host execution**: The host `zenpie-agent` executor verifies every path against `capabilities.agent_paths`, saves a backup snapshot, displays an interactive Diff preview in ZenPie Desktop, and writes atomically through `zenpie-edit` (preserving Zed's native JSONC comments, trailing commas, indentation, BOM, and LF/CRLF endings) and the SHA-256 managed-block engine.
- **Drift protection & rollback**: Manual edits inside a `<!-- zenpie:begin/end -->` block or hash-tracked prompt file trigger drift detection before any overwrite, and every sync supports one-click rollback or clean unsync.
