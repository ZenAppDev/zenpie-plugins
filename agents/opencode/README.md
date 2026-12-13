# OpenCode Adapter (`agent-opencode`)

This is the official ZenPie `agent` plugin for OpenCode. It runs in ZenPie Desktop's local `zenpie-agent` process (`slot = "agent"`, `cardinality = "multi"`, `activation = "lazy"`). It syncs your ZenPie profile into OpenCode's own config files, so OpenCode can use ZenPie's models and tools without you editing those files by hand.

This plugin does not write files itself. It returns a sync plan, and `zenpie-agent` checks every path against [plugin.toml](plugin.toml), keeps a backup, and lets you preview the changes before anything is written. The host keeps your comments, formatting, and line endings when it writes. If you edited text inside a ZenPie-managed block, the sync stops instead of overwriting it.

## What it syncs

- **Models**: the `providers.zenpie` entry and the default model in `~/.config/opencode/opencode.json` (global) or `$WORKSPACE/opencode.json` (workspace). The entry follows OpenCode's V2 schema (https://opencode.ai/config.json).
- **MCP**: the `mcp.servers.zenpie` entry in the same `opencode.json`, pointing at the `/mcp` gateway.
- **Skills**: static skills go into `~/.config/opencode/skills/` (global) or `$WORKSPACE/.opencode/skills/` (workspace). Dynamic skills are packed into one router skill named `zenpie-skills`. Its `SKILL.md` lists each skill and points to the full text, which the agent reads only when a task matches. The router is built in [`kit/src/agent_skills.rs`](../../kit/src/agent_skills.rs).
- **Rules**: instruction rules go into a ZenPie-managed block in `AGENTS.md` (`~/.config/opencode/AGENTS.md` globally, `$WORKSPACE/AGENTS.md` in a workspace). Text you wrote outside the block is left alone.
- **Web search**: `web_search` and `fetch` come from the `tools-web-search` plugin and reach the agent through the `/mcp` gateway. They show up when that plugin is enabled for this agent in the MCP assignment table; there is no separate switch here.

## Quirk

This plugin targets the OpenCode V2 schema only. The MCP entry sets `"oauth": false` because OpenCode would otherwise start OAuth discovery against ZenPie's local gateway, which expects a bearer key instead. Keys left behind by the old V1 adapter (`provider.zenpie` and `mcp.zenpie`) are removed during sync.

The global config always lives under `~/.config/opencode/` on every platform. That keeps Windows on the same path OpenCode reads by default, instead of switching to `%APPDATA%`.
