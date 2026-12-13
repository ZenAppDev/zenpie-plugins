# Zed Editor Adapter (`agent-zed`)

Official ZenPie `agent` plugin for [Zed Editor](https://zed.dev/). Runs inside ZenPie Desktop's local `zenpie-agent` Wasm sandbox (`slot = "agent"`, `cardinality = "multi"`, `activation = "lazy"`).

The plugin never writes to disk: it returns a `SyncPlan`, and the host `zenpie-agent` executor re-validates every path against `capabilities.agent_paths`, keeps a backup snapshot, shows a line-level diff, then writes atomically through `zenpie-edit` (comment-, format-, BOM- and line-ending preserving) and the SHA-256 managed-block engine. Manual edits inside a managed block pause the overwrite and are never silently clobbered. The authoritative writable-path and binary-probe list lives in [`agent_paths` / `probe_binaries` in `plugin.toml`](plugin.toml).

## 4-Dimensional `Plan-Only` Sync

ZenPie Desktop builds a Global or Workspace Profile across four orthogonal dimensions (`sync_models`, `sync_mcp`, skills, `AGENTS.md`) and ownership modes (`merge` or `full_takeover`), passing it to `agent::plan-sync` (and `agent::plan-unsync` for clean detach):

1. **Models & Routing**: Configures Zed's `language_models.openai_compatible.ZenPie` block (with rich `available_models` metadata: `display_name`, `max_output_tokens`, `capabilities`) and `agent.default_model` inside `$CONFIG_DIR/zed/settings.json` (or `$WORKSPACE/.zed/settings.json`) to route requests through `zenpie` (default `http://127.0.0.1:3625/v1`). ZenPie Desktop pairs this with OS keychain credential synchronization so Zed recognizes the ZenPie provider as authenticated across Windows, macOS, and Linux.
2. **MCP (Static / Dynamic)**: Registers ZenPie under `context_servers` in `settings.json` using `/mcp` or the `zenpie mcp --profile zed` stdio bridge, honoring the per-agent static (full tool schemas) vs dynamic (progressive catalog + lazy spawn) toggle.
3. **Skills & Prompts (Static / Dynamic)**:
   - **Static (`static`)**: Syncs enabled skills as managed prompt documents under `$CONFIG_DIR/zed/prompts/` (using hash-tracked managed files or platform directory mapping where applicable).
   - **Dynamic (`dynamic`)**: Exposes only the compact L1 skill index (name + trigger summary) and loads L2 `SKILL.md` content and L3 assets on demand via the MCP/skills bridge.
4. **`.rules` / `AGENTS.md` Managed Blocks**:
   - Web search is an MCP tool (`web_search` / `fetch`) served by ZenPie Core's built-in MCP hub; its visibility follows the MCP assignment matrix, not a separate switch.
   - Managed instruction rules are written inside a SHA-256 guarded `<!-- zenpie:begin ... sha256="..." -->` ... `<!-- zenpie:end -->` block in `$CONFIG_DIR/zed/AGENTS.md` (Global), `$WORKSPACE/.rules`, and/or `$WORKSPACE/AGENTS.md` (and prompt library entries under `$CONFIG_DIR/zed/prompts/**`), leaving handwritten text untouched in `merge` mode (or taking full ownership in `full_takeover` mode).

## Quirk

- Credentials are written to the OS keychain (Windows Credential Manager, macOS Keychain, libsecret) so Zed treats the ZenPie provider as authenticated; workspace rules may live in `$WORKSPACE/.rules` in addition to `AGENTS.md`.
