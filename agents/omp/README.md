# Oh My Pi Agent Adapter (`agent-omp`)

Official ZenPie `agent` plugin for [Oh My Pi](https://omp.sh/) (`omp` / `can1357/oh-my-pi`). Runs inside ZenPie Desktop's local `zenpie-agent` Wasm sandbox (`slot = "agent"`, `cardinality = "multi"`, `activation = "lazy"`).

## Detection

Detection relies solely on the host's read-only `host-local-probe` interface within declared capabilities:

- **Binary probe**: checks `probe_binaries = ["omp"]` through the platform PATH resolver and standard installer locations (`~/.local/bin`, `~/.bun/bin`, Windows `%LOCALAPPDATA%\omp\omp.exe`).
- **Config probe**: inspects only the whitelisted virtual paths under `~/.omp/agent/` and `$WORKSPACE/` to detect installation status, active sync dimensions, and configuration drift.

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

## Config Files & Formats

| Virtual Path | Scope | Format | `SyncPlan` Operation | Purpose |
| --- | --- | --- | --- | --- |
| `~/.omp/agent/models.yml` | Global | `yaml` | `EditStructured` | `providers.zenpie` base URL, auth mode, `compat`, and model catalog |
| `~/.omp/agent/config.yml` | Global | `yaml` | `EditStructured` | `modelRoles.default` and `defaultThinkingLevel` selection |
| `~/.omp/agent/mcp.json` | Global | `jsonc` | `EditStructured` | Native OMP `mcpServers.zenpie` Streamable HTTP gateway entry |
| `~/.omp/agent/AGENTS.md` | Global | `markdown` | `EditManagedMarkdown` | Global ZenPie managed instruction block |
| `~/.omp/agent/skills/**` | Global | `markdown` | `SyncSkill` | Global static skill mappings (`SKILL.md` + assets) |
| `$WORKSPACE/.omp/config.yml` | Workspace | `yaml` | `EditStructured` | Project-level `modelRoles.default` / `defaultThinkingLevel` override |
| `$WORKSPACE/.omp/mcp.json` | Workspace | `jsonc` | `EditStructured` | Project-level `mcpServers.zenpie` Streamable HTTP gateway entry |
| `$WORKSPACE/.omp/skills/**` | Workspace | `markdown` | `SyncSkill` | Project-scoped static skill mappings |
| `$WORKSPACE/AGENTS.md` | Workspace | `markdown` | `EditManagedMarkdown` | Project-level managed instruction block |

## Safety & `Plan-Only` Write Guarantee

- **Zero direct disk writes**: `agent-omp` runs with `http_allow_hosts = []`, `storage = false`, and read-only probe access only. It returns a declarative `SyncPlan` and never performs disk writes itself.
- **Format-preserving host execution**: The host `zenpie-agent` executor checks every path against `capabilities.agent_paths`, saves a backup snapshot, displays a Diff preview in ZenPie Desktop, and writes atomically through `zenpie-edit` (preserving YAML/JSONC comments, indentation, BOM, and LF/CRLF endings) and the managed-block engine.
- **Drift protection & rollback**: Manual changes inside a `<!-- zenpie:begin/end -->` block or hash-tracked skill copy pause automatic overwrite until confirmed, with one-click rollback and clean unsync.
