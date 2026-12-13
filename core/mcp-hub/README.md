# MCP Hub (`mcp-hub`)

`mcp-hub` is ZenPie's exclusive MCP control plugin. It uses the `mcp` slot with `cardinality = "exclusive"` and eager activation, runs inside `zenpie`, and appears in the desktop sidebar under 「工具与技能」. It collects tools from the MCP servers and tool plugins you configure, then decides which AI tool may use which tool, and whether the full tool definition is loaded up front or only when needed. It contains no built-in search engine or media service of its own. Web search comes from the [`tools-web-search`](../../tools/web-search/README.md) plugin and media generation from [`tools-media-gen](../../tools/media-gen/README.md). Both are governed by the same assignment settings as MCP servers.

## How to use

Add each upstream MCP server in the settings page, then set its assignments: which AI tools may use it, whether it is enabled at all, and whether its tools load statically (full definitions up front) or dynamically (name and summary first, full definition on demand).

There are three kinds of entries:

- **Remote and loopback HTTP servers** (`url`): Streamable HTTP servers answering in JSON or SSE. Credentials come from encrypted KeyPool entries, either as a Bearer token (`auth_pool`) or as named headers (`auth_headers`). Plain HTTP is accepted only for loopback addresses (`127.0.0.0/8`, `::1`). Remote servers must use HTTPS, and private, link-local, and cloud metadata addresses are blocked by the host.
- **Local stdio servers** (`command`, `args`, `env`): programs the host starts on this machine and talks to over its `mcp_stdio_call` bridge. `mcp-hub` runs the MCP handshake. The host checks the command, limits the environment, and cleans up the process tree. Environment values are KeyPool names only, such as `{"name": "GITHUB_TOKEN", "pool": "mcp-github-0"}`. The real values are resolved when the server starts, are never shown in the settings table, and never written to logs.
- **Tools from other sources**: standalone `tools` slot plugins (listed as `tool:<plugin_id>::<name>`) and peer instances (listed as `peer:<peer_id>`). Entries with no assignment stay hidden, so a tool reaches an AI tool only after you assign it.

A complete settings example, with `servers` and `assignments`, is in the doc comment at the top of [`src/lib.rs`](src/lib.rs).

The settings page also imports server definitions pasted as JSON (`mcpServers` objects, a single server object, a bare URL, a `curl` command, or a `claude mcp add` command line). Pasted secrets are removed from the imported text and stored as KeyPool entries instead. The page can also search the Official MCP Registry, Glama, and Smithery for servers to add. Those catalogs only add remote HTTPS endpoints. No plaintext secret crosses the plugin boundary at any point.

## Permissions

- `allow_local_http` allows plain HTTP requests to loopback addresses that you configured and granted. It does not open private networks: LAN, link-local, CGNAT, and cloud metadata addresses stay blocked.
- `mcp_stdio` allows starting local stdio servers through the host bridge. In headless or remote server mode it stays off unless the operator starts the host with `--allow-stdio-mcp`.

Both permissions were added after version 0.0.3. Upgrading from 0.0.3 or earlier asks the user to confirm the wider permissions again.

## Limitations

- A peer tool is forwarded by the host in one step. Peer entries are hidden until you assign them.
- Tool calls for `tool:*` entries go directly to the plugin that owns the tool. `mcp-hub` only decides which tools are visible to which AI tool.
