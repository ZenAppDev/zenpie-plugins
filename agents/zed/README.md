# Zed Adapter (`agent-zed`)

This is the official ZenPie `agent` plugin for Zed. It runs in ZenPie Desktop's local `zenpie-agent` process (`slot = "agent"`, `cardinality = "multi"`, `activation = "lazy"`). It syncs your ZenPie profile into Zed's own config files, so Zed can use ZenPie's models and tools without you editing those files by hand.

This plugin does not write files itself. It returns a sync plan, and `zenpie-agent` checks every path against [plugin.toml](plugin.toml), keeps a backup, and lets you preview the changes before anything is written. The host keeps your comments, formatting, and line endings when it writes. If you edited text inside a ZenPie-managed block, the sync stops instead of overwriting it.

## What it syncs

- **Models**: the `ZenPie` provider under `language_models.openai_compatible`, the available models, and the default model in `$CONFIG_DIR/zed/settings.json` (global) or `$WORKSPACE/.zed/settings.json` (workspace).
- **MCP**: the `context_servers.zenpie` entry in the same `settings.json`, pointing at the `/mcp` gateway.
- **Skills**: static skills go into `$CONFIG_DIR/zed/prompts/`. Dynamic skills are packed into one router skill named `zenpie-skills`. Its `SKILL.md` lists each skill and points to the full text, which the agent reads only when a task matches. The router is built in [`kit/src/agent_skills.rs`](../../kit/src/agent_skills.rs).
- **Rules**: instruction rules go into a ZenPie-managed block in `$CONFIG_DIR/zed/AGENTS.md` (global) or `$WORKSPACE/.rules` (workspace). Text you wrote outside the blocks is left alone.
- **Web search**: `web_search` and `fetch` come from the `tools-web-search` plugin and reach the agent through the `/mcp` gateway. They show up when that plugin is enabled for this agent in the MCP assignment table; there is no separate switch here.

## Quirk

The API key is not written into `settings.json`. It goes to the operating system's credential store (Windows Credential Manager, macOS Keychain, or Linux Secret Service), so Zed treats the ZenPie provider as signed in while the key itself stays out of the settings file.

Workspace rules go in `.rules`, not `AGENTS.md`, so look there first if your rules seem to be missing in a workspace.
