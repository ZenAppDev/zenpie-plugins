# Web Search & Fetch (`tools-web-search`)

`tools-web-search` is a ZenPie `tools` slot plugin with `cardinality = "multi"` and lazy activation. It runs inside `zenpie` and registers two MCP tools through the `tools` slot contract: `web_search` for searching the web, and `fetch` for reading a page's main text.

## How to use

Pick one or more search sources in the settings page and add each source's key if it needs one. Supported sources are `anysearch`, `tavily`, `exa`, `brave`, and a self-hosted SearXNG instance you point at your own host. AnySearch can also run without a key. SearXNG works through a host you grant at runtime. Then any MCP client can call `web_search` with a query, and call `fetch` with a URL to get readable page text.

When more than one source is enabled, `web_search` tries them in order and moves to the next when one fails. You can also ask it to mix results from several sources and remove duplicates, and to limit results to allowed domains or exclude blocked ones. A source that returns an auth failure, runs out of quota, or is rate limited cools down for a while, so later queries go straight to a healthy source. Repeat queries for the same search are served from a short-lived cache.

`fetch` only uses sources that can extract page text (`anysearch`, `tavily`, and `exa`). It checks the URL before fetching and refuses requests to private or metadata addresses, and it does not follow redirects to a different origin.

## Limitations

- Results depend on which sources you configured and their keys. With no source enabled, `web_search` has nothing to query. With only keyless sources, rate limits are looser but can still apply.
- The settings page is rendered from the plugin's own schema, so the available sources and key fields always match what the plugin supports. Flat on/off switches in the page take precedence over older `sources` lists in saved settings.
