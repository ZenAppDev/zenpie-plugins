# Claude Code Adapter (`agent-claude`)

This is the official ZenPie `agent` plugin for Claude Code. It runs in ZenPie Desktop's local `zenpie-agent` process (`slot = "agent"`, `cardinality = "multi"`, `activation = "lazy"`). It syncs your ZenPie profile into Claude Code's own config files, so Claude Code can use ZenPie's models and tools without you editing those files by hand.

This plugin does not write files itself. It returns a sync plan, and `zenpie-agent` checks every path against [plugin.toml](plugin.toml), keeps a backup, and lets you preview the changes before anything is written. The host keeps your comments, formatting, and line endings when it writes. If you edited text inside a ZenPie-managed block, the sync stops instead of overwriting it.

## What it syncs

- **Models**: the endpoint and API key in `~/.claude/settings.json` for a global profile, or `$WORKSPACE/.claude/settings.json` for a workspace profile. Claude Code then routes its requests through ZenPie.
- **MCP**: the ZenPie server entry that points at the `/mcp` gateway. Global servers go in `~/.claude.json`, and workspace servers go in `$WORKSPACE/.mcp.json`.
- **Skills**: static skills go into `~/.claude/skills/` (global) or `$WORKSPACE/.claude/skills/` (workspace). Dynamic skills are packed into one router skill named `zenpie-skills`. Its `SKILL.md` lists each skill and points to the full text, which the agent reads only when a task matches. The router is built in [`kit/src/agent_skills.rs`](../../kit/src/agent_skills.rs).
- **Rules**: instruction rules go into a ZenPie-managed block in `CLAUDE.md` (`~/.claude/CLAUDE.md` globally, `$WORKSPACE/CLAUDE.md` in a workspace). Text you wrote outside the block is left alone.
- **Web search**: `web_search` and `fetch` come from the `tools-web-search` plugin and reach the agent through the `/mcp` gateway. They show up when that plugin is enabled for this agent in the MCP assignment table; there is no separate switch here.

## Quirk

MCP servers are split across two files. Global servers live in `~/.claude.json`, and workspace servers live in `$WORKSPACE/.mcp.json`. Claude Code treats these as separate scopes, so do not expect a server you added for one scope to appear in the other.
