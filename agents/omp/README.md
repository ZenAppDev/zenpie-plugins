# Oh My Pi Agent Adapter (`agent-omp`)

Official ZenPie `agent` plugin for [Oh My Pi](https://omp.sh/) (`omp` / `can1357/oh-my-pi`). Runs inside ZenPie Desktop's local `zenpie-agent` Wasm sandbox (`slot = "agent"`, `cardinality = "multi"`, `activation = "lazy"`).

The plugin never writes to disk: it returns a `SyncPlan`, and the host `zenpie-agent` executor re-validates every path against `capabilities.agent_paths`, keeps a backup snapshot, shows a line-level diff, then writes atomically through `zenpie-edit` (comment-, format-, BOM- and line-ending preserving) and the SHA-256 managed-block engine. Manual edits inside a managed block pause the overwrite and are never silently clobbered. The authoritative writable-path and binary-probe list lives in [`agent_paths` / `probe_binaries` in `plugin.toml`](plugin.toml).

## 4-Dimensional `Plan-Only` Sync

ZenPie Desktop builds a Global or Workspace Profile across four dimensions and invokes `agent::plan-sync` (or `agent::plan-unsync` when disconnecting):

1. **Models & Model Roles (`models.yml` / `config.yml`)**:
   - Registers `providers.zenpie` in `~/.omp/agent/models.yml` (YAML) pointing at `zenpie` (default `http://127.0.0.1:3625/v1`, `api = "openai-completions"`), using native `auth: none` for keyless local gateways or `auth: apiKey` + `apiKey` when keyed, `compat.supportsReasoningEffort: true`, deduplicated model entries, OMP `thinking: { mode: "effort", efforts: [...] }` for reasoning-capable models, and strictly clamped `contextWindow` / `maxTokens`.
   - Sets `modelRoles.default = "zenpie/<model-id>"` (clearing stale `modelRoles.default` when the synced model list is empty) and clamps `defaultThinkingLevel` to the active default model's supported OMP thinking levels in `~/.omp/agent/config.yml` or `$WORKSPACE/.omp/config.yml`.
2. **MCP (Native `mcp.json`)**:
   - Registers `mcpServers.zenpie` (`"type": "http"`, `"url": "<base>/mcp"`, plus `"headers": {"Authorization": "Bearer <key>"}` when an API key is configured) in OMP's native MCP config (`~/.omp/agent/mcp.json` globally and `$WORKSPACE/.omp/mcp.json` for project scope).
   - Setting an explicit `Authorization` header disables OMP's automatic URL-keyed OAuth fallback for that server.
3. **Skills (Static / Dynamic)**:
   - **Static (`static`)**: Maps enabled skills into `~/.omp/agent/skills/` or `$WORKSPACE/.omp/skills/` via hash-tracked managed copies (`SKILL.md` + supporting assets).
   - **Dynamic (`dynamic`)**: When the host passes optional `dynamic_skills[]`, synthesizes a single `zenpie-skills` progressive router skill (`SKILL.md` index + hidden `.skills/<name>/*` bodies loaded on demand) alongside ZenPie's `/mcp` skills bridge.
4. **`AGENTS.md` Managed Block**:
   - Instruction snippets are placed inside a SHA-256 guarded `<!-- zenpie:begin ... sha256="..." -->` ... `<!-- zenpie:end -->` block in `~/.omp/agent/AGENTS.md` or `$WORKSPACE/AGENTS.md`, preserving all handwritten instructions outside the block.

## Quirk

- Models are split across two YAML files: the `providers.zenpie` catalog, `compat`, and `thinking` ladders live in `models.yml`, while `modelRoles.default` and `defaultThinkingLevel` live in `config.yml`. Binary probing also checks standard installer locations (`~/.local/bin`, `~/.bun/bin`, Windows `%LOCALAPPDATA%\omp\omp.exe`) besides PATH.
