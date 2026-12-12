# Pi Agent Adapter (`agent-pi`)

Official ZenPie `agent` plugin for [Pi](https://pi.dev/) (`@earendil-works/pi-coding-agent`). Runs inside ZenPie Desktop's local `zenpie-agent` Wasm sandbox (`slot = "agent"`, `cardinality = "multi"`, `activation = "lazy"`).

## Detection

Detection relies solely on the host's read-only `host-local-probe` interface within declared capabilities:

- **Binary probe**: checks `probe_binaries = ["pi"]` through the platform PATH resolver and reads CLI version info.
- **Config probe**: inspects only the whitelisted virtual paths under `~/.pi/agent/` and `$WORKSPACE/` to detect installation status, active sync dimensions, and configuration drift.

## 4-Dimensional `Plan-Only` Sync

ZenPie Desktop builds a Global or Workspace Profile across four dimensions and invokes `agent::plan-sync` (or `agent::plan-unsync` when disconnecting):

1. **Models & Routing**:
   - Registers `providers.zenpie` in `~/.pi/agent/models.json` (schema: `https://pi.dev/schemas/models.schema.json`) pointing at `zenpie` (default `http://127.0.0.1:3625/v1`, `api = "openai-completions"`), with `compat.sendSessionAffinityHeaders = true`, `compat.promptCacheKeyMode = "enabled"`, `compat.supportsReasoningEffort = true`, deduplicated model entries, full 7-level `thinkingLevelMap` (`off`/`minimal`/`low`/`medium`/`high`/`xhigh`/`max`) preserving each model's real supported reasoning levels, and `contextWindow` / `maxTokens` strictly clamped so `maxTokens <= contextWindow` (and small windows `< 16384` clamp below Pi's default `16384` output cap).
   - Escapes literal `$` / leading `!` in API keys per Pi's config-value syntax, and supplies a `"zenpie"` placeholder `apiKey` when targeting a keyless local gateway (Pi requires a configured auth value before custom models appear in `/model`).
   - Selects `defaultProvider = "zenpie"`, `defaultModel` (removing stale `defaultModel` when the synced model list is empty), and clamps `defaultThinkingLevel` to the active `defaultModel`'s real supported Pi levels in `~/.pi/agent/settings.json` or `$WORKSPACE/.pi/settings.json`.
   - Pi 1.x reloads `~/.pi/agent/models.json` automatically whenever `/model` is opened or `/reload` is run in an interactive session; ZenPie Desktop triggers plan-sync to keep `models.json` updated whenever provider, key, model selection, or policy settings change.
2. **MCP (Native `mcp.json`)**:
   - Registers `mcpServers.zenpie` (`"type": "http"`, `"url": "<base>/mcp"`, plus `"headers": {"Authorization": "Bearer <key>"}` when an API key is configured, with literal `$` escaped as `$$` for Pi's config-value header resolver) in Pi's built-in MCP config (`~/.pi/agent/mcp.json` globally and `$WORKSPACE/.pi/mcp.json` for project scope; schema: `https://pi.dev/schemas/mcp.schema.json`).
   - When the host passes optional `gateway.mcp_description`, writes a compact (`<= 250` chars) `mcpServers.zenpie.description` so Pi's Turn 1 system prompt advertises ZenPie's MCP capabilities (such as `generate_image`, `generate_video`, `web_search`, `fetch`, and connected servers) even before lazy MCP connection.
   - Sending an `Authorization` header disables Pi's OAuth auto-discovery for that server. Note that Pi loads project-level `.pi/mcp.json` only after the workspace is granted project trust.
   - Tool exposure (static full schemas vs. dynamic discovery) is controlled server-side by ZenPie Core's built-in MCP hub and integrates with Pi's built-in MCP client (`builtin:mcp`, `/mcp`, `pi mcp list`).
3. **Skills (Static / Dynamic)**:
   - **Static (`static`)**: Maps enabled skills into `~/.pi/agent/skills/` or `$WORKSPACE/.pi/skills/` via hash-tracked managed copies (`SKILL.md` + supporting assets).
   - **Dynamic (`dynamic`)**: When the host passes optional `dynamic_skills[]`, synthesizes a single `magpie`-style `zenpie-skills` router skill (`SKILL.md` with an adaptive `<= 1024`-char frontmatter `description` indexing all dynamic skills, plus bundled full `SKILL.md`/assets tucked under hidden `.skills/<name>/...` so Pi never double-loads them at startup and reads the matching skill on demand).
4. **`AGENTS.md` Managed Block**:
   - Web search is an MCP tool (`web_search` / `fetch`) served by ZenPie Core's built-in MCP hub; its visibility follows the MCP assignment matrix, not a separate switch.
   - Instruction snippets are placed inside a SHA-256 guarded `<!-- zenpie:begin ... sha256="..." -->` ... `<!-- zenpie:end -->` block in `AGENTS.md`, preserving all handwritten instructions outside the block.

## Config Files & Formats

| Virtual Path | Scope | Format | `SyncPlan` Operation | Purpose |
| --- | --- | --- | --- | --- |
| `~/.pi/agent/models.json` | Global | `jsonc` | `EditStructured` | `providers.zenpie` base URL, API key, `compat` cache/affinity flags, and model catalog |
| `~/.pi/agent/settings.json` | Global | `jsonc` | `EditStructured` | `defaultProvider`, `defaultModel`, and `defaultThinkingLevel` selection |
| `~/.pi/agent/mcp.json` | Global | `jsonc` | `EditStructured` | Native Pi `mcpServers.zenpie` Streamable HTTP gateway entry |
| `~/.pi/agent/AGENTS.md` | Global | `markdown` | `EditManagedMarkdown` | Global ZenPie managed instruction block |
| `~/.pi/agent/skills/**` | Global | `markdown` | `SyncSkill` | Global static skill mappings (`SKILL.md` + assets) |
| `$WORKSPACE/.pi/settings.json` | Workspace | `jsonc` | `EditStructured` | Project-level `defaultProvider` / `defaultModel` / `defaultThinkingLevel` override |
| `$WORKSPACE/.pi/mcp.json` | Workspace | `jsonc` | `EditStructured` | Project-level `mcpServers.zenpie` Streamable HTTP gateway entry |
| `$WORKSPACE/.pi/skills/**` | Workspace | `markdown` | `SyncSkill` | Project-scoped static skill mappings |
| `$WORKSPACE/AGENTS.md` | Workspace | `markdown` | `EditManagedMarkdown` | Project-level managed instruction block |

## Safety & `Plan-Only` Write Guarantee

- **Zero direct disk writes**: `agent-pi` runs with `http_allow_hosts = []`, `storage = false`, and read-only probe access only. It returns a declarative `SyncPlan` and never performs disk writes itself.
- **Format-preserving host execution**: The host `zenpie-agent` executor checks every path against `capabilities.agent_paths`, saves a backup snapshot, displays a Diff preview in ZenPie Desktop, and writes atomically through `zenpie-edit` (preserving JSONC comments, indentation, BOM, and LF/CRLF endings) and the managed-block engine.
- **Drift protection & rollback**: Manual changes inside a `<!-- zenpie:begin/end -->` block or hash-tracked skill copy pause automatic overwrite until confirmed, with one-click rollback and clean unsync.
