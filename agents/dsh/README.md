# Dsh Adapter (`agent-dsh`)

This is the official ZenPie `agent` plugin for Dsh. It runs in ZenPie Desktop's local `zenpie-agent` process (`slot = "agent"`, `cardinality = "multi"`, `activation = "lazy"`). It syncs your ZenPie profile into Dsh's own config files, so Dsh can use ZenPie's models and tools without you editing those files by hand.

This plugin does not write files itself. It returns a sync plan, and `zenpie-agent` checks every path against [plugin.toml](plugin.toml), keeps a backup, and lets you preview the changes before anything is written. The host keeps your comments, formatting, and line endings when it writes. If you edited text inside a ZenPie-managed block, the sync stops instead of overwriting it.

## What it syncs

- **Models**: the `zenpie` provider, its endpoint, API key, and model entries in `$CONFIG_DIR/dsh/config.toml`. An older install may still use `~/.dsh/config.toml`.
- **MCP**: the ZenPie entry in the same `config.toml`, pointing at the `/mcp` gateway.
- **Skills**: static skills go into `$CONFIG_DIR/dsh/skills/`, or `~/.dsh/skills/` on an older install. Dynamic skills are packed into one router skill named `zenpie-skills`. Its `SKILL.md` lists each skill and points to the full text, which the agent reads only when a task matches. The router is built in [`kit/src/agent_skills.rs`](../../kit/src/agent_skills.rs).
- **Rules**: instruction rules go into a ZenPie-managed block in `AGENTS.md` (`$CONFIG_DIR/dsh/AGENTS.md` globally, `$WORKSPACE/AGENTS.md` in a workspace). Text you wrote outside the block is left alone.
- **Web search**: `web_search` and `fetch` come from the `tools-web-search` plugin and reach the agent through the `/mcp` gateway. They show up when that plugin is enabled for this agent in the MCP assignment table; there is no separate switch here.

## Quirk

The current global config path is `$CONFIG_DIR/dsh/config.toml`. The older `~/.dsh/` layout is still detected as a fallback, so an old install keeps working, but new setups should use `$CONFIG_DIR/dsh/`.
