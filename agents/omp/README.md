# Oh My Pi Adapter (`agent-omp`)

This is the official ZenPie `agent` plugin for Oh My Pi. It runs in ZenPie Desktop's local `zenpie-agent` process (`slot = "agent"`, `cardinality = "multi"`, `activation = "lazy"`). It syncs your ZenPie profile into Oh My Pi's own config files, so Oh My Pi can use ZenPie's models and tools without you editing those files by hand.

This plugin does not write files itself. It returns a sync plan, and `zenpie-agent` checks every path against [plugin.toml](plugin.toml), keeps a backup, and lets you preview the changes before anything is written. The host keeps your comments, formatting, and line endings when it writes. If you edited text inside a ZenPie-managed block, the sync stops instead of overwriting it.

## What it syncs

- **Models**: the `providers.zenpie` catalog in `~/.omp/agent/models.yml`, with each model's endpoint, limits, and supported thinking levels. The default model and thinking level go in `~/.omp/agent/config.yml` (global) or `$WORKSPACE/.omp/config.yml` (workspace). Token limits are clamped so a model's output limit never exceeds its context window, and the thinking level is clamped to what the default model actually supports. The exact limits and field names are defined in [src/lib.rs](src/lib.rs).
- **MCP**: the `mcpServers.zenpie` entry in `~/.omp/agent/mcp.json` (global) or `$WORKSPACE/.omp/mcp.json` (workspace), pointing at the `/mcp` gateway.
- **Skills**: static skills go into `~/.omp/agent/skills/` (global) or `$WORKSPACE/.omp/skills/` (workspace). Dynamic skills are packed into one router skill named `zenpie-skills`. Its `SKILL.md` lists each skill and points to the full text, which the agent reads only when a task matches. The router is built in [`kit/src/agent_skills.rs`](../../kit/src/agent_skills.rs).
- **Rules**: instruction rules go into a ZenPie-managed block in `AGENTS.md` (`~/.omp/agent/AGENTS.md` globally, `$WORKSPACE/AGENTS.md` in a workspace). Text you wrote outside the block is left alone.
- **Web search**: `web_search` and `fetch` come from the `tools-web-search` plugin and reach the agent through the `/mcp` gateway. They show up when that plugin is enabled for this agent in the MCP assignment table; there is no separate switch here.

## Quirk

Model settings are split across two YAML files: the provider catalog lives in `models.yml`, while `modelRoles.default` and `defaultThinkingLevel` live in `config.yml`. If the default model looks wrong, check both files.

When an API key is set, the plugin sends it in an `Authorization` header, and that stops Oh My Pi from falling back to its automatic OAuth flow for this server.

Detection checks common install folders besides `PATH`, such as `~/.local/bin` and `~/.bun/bin`, and on Windows `%LOCALAPPDATA%\omp\omp.exe`.
