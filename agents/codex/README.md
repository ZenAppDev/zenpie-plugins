# Codex CLI Adapter (`agent-codex`)

This is the official ZenPie `agent` plugin for Codex CLI. It runs in ZenPie Desktop's local `zenpie-agent` process (`slot = "agent"`, `cardinality = "multi"`, `activation = "lazy"`). It syncs your ZenPie profile into Codex CLI's own config files, so Codex CLI can use ZenPie's models and tools without you editing those files by hand.

This plugin does not write files itself. It returns a sync plan, and `zenpie-agent` checks every path against [plugin.toml](plugin.toml), keeps a backup, and lets you preview the changes before anything is written. The host keeps your comments, formatting, and line endings when it writes. If you edited text inside a ZenPie-managed block, the sync stops instead of overwriting it.

## What it syncs

- **Models**: the `zenpie` model provider, its endpoint and API key, and the model entries in `~/.codex/config.toml` (global) or `$WORKSPACE/.codex/config.toml` (workspace).
- **MCP**: the `[mcp_servers.zenpie]` entry in the same `config.toml`, pointing at the `/mcp` gateway.
- **Skills**: static skills go into `~/.codex/skills/` (global) or `$WORKSPACE/.codex/skills/` (workspace). Dynamic skills are packed into one router skill named `zenpie-skills`. Its `SKILL.md` lists each skill and points to the full text, which the agent reads only when a task matches. The router is built in [`kit/src/agent_skills.rs`](../../kit/src/agent_skills.rs).
- **Rules**: instruction rules go into a ZenPie-managed block in `AGENTS.md` (`~/.codex/AGENTS.md` globally, `$WORKSPACE/AGENTS.md` in a workspace). Text you wrote outside the block is left alone.
- **Web search**: `web_search` and `fetch` come from the `tools-web-search` plugin and reach the agent through the `/mcp` gateway. They show up when that plugin is enabled for this agent in the MCP assignment table; there is no separate switch here.

## Quirk

Skills live in the `~/.codex/skills/` directory, not in `config.toml`. Only the provider, profile, and MCP entries are in `config.toml`, and that file is TOML, so its table order and comments matter when the file is edited.

## Before you use it

In merge mode the plugin adds a `zenpie` profile and leaves your current default provider unchanged. Pick the `zenpie` profile in Codex when you want Codex to run through ZenPie.
