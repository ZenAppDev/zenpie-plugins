# Pi Adapter (`agent-pi`)

This is the official ZenPie `agent` plugin for Pi. It runs in ZenPie Desktop's local `zenpie-agent` process (`slot = "agent"`, `cardinality = "multi"`, `activation = "lazy"`). It syncs your ZenPie profile into Pi's own config files, so Pi can use ZenPie's models and tools without you editing those files by hand.

This plugin does not write files itself. It returns a sync plan, and `zenpie-agent` checks every path against [plugin.toml](plugin.toml), keeps a backup, and lets you preview the changes before anything is written. The host keeps your comments, formatting, and line endings when it writes. If you edited text inside a ZenPie-managed block, the sync stops instead of overwriting it.

## What it syncs

- **Models**: the `providers.zenpie` catalog in `~/.pi/agent/models.json`, with each model's endpoint, limits, and supported thinking levels, plus the default provider, default model, and thinking level in `~/.pi/agent/settings.json` (global) or `$WORKSPACE/.pi/settings.json` (workspace). Token limits are clamped so a model's output limit never exceeds its context window, and the thinking level is clamped to what the default model actually supports. The exact limits and field names are defined in [src/lib.rs](src/lib.rs).
- **MCP**: the `mcpServers.zenpie` entry in `~/.pi/agent/mcp.json` (global) or `$WORKSPACE/.pi/mcp.json` (workspace), pointing at the `/mcp` gateway.
- **Skills**: static skills go into `~/.pi/agent/skills/` (global) or `$WORKSPACE/.pi/skills/` (workspace). Dynamic skills are packed into one router skill named `zenpie-skills`. Its `SKILL.md` lists each skill and points to the full text, which the agent reads only when a task matches. The router is built in [`kit/src/agent_skills.rs`](../../kit/src/agent_skills.rs).
- **Rules**: instruction rules go into a ZenPie-managed block in `AGENTS.md` (`~/.pi/agent/AGENTS.md` globally, `$WORKSPACE/AGENTS.md` in a workspace). Text you wrote outside the block is left alone.
- **Web search**: `web_search` and `fetch` come from the `tools-web-search` plugin and reach the agent through the `/mcp` gateway. They show up when that plugin is enabled for this agent in the MCP assignment table; there is no separate switch here.

## Quirk

Pi reads `$` and a leading `!` in config values specially: `$NAME` looks like an environment variable, and a leading `!cmd` looks like a command to run. The plugin therefore escapes those characters in API keys and headers, so a key that happens to contain them is stored literally.

A keyless local gateway still needs an `apiKey` value before Pi shows custom models in `/model`, so the plugin writes a `zenpie` placeholder key in that case. When a real key is sent in the `Authorization` header, Pi skips OAuth auto-discovery for that server.

## Before you use it

Pi loads a workspace `.pi/mcp.json` only after you grant the workspace project trust. Without that trust, workspace MCP servers stay inactive even though the sync succeeded.
