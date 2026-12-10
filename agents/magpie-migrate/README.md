# Magpie Migration (`agent-magpie-migrate`)

Official ZenPie `agent` plugin that imports provider and remote MCP server definitions from [magpie](https://github.com/yetone/magpie) into ZenPie. Runs inside ZenPie Desktop's local `zenpie-agent` Wasm sandbox (`slot = "agent"`, `cardinality = "multi"`, `activation = "lazy"`). Requires ZenPie v0.4.4 or later: the built-in MCP hub stores its servers in the first-class `mcp` section of `gateway.json`, which older hosts do not have. `provider-std` 1.0.2 must be published before or in the same release as this plugin: Desktop-style instance arrays require it, while existing legacy object maps remain compatible with `provider-std` 1.0.1.

## What Gets Imported

The plugin reads magpie's `providers.json` and `library.json` and merges what ZenPie can use into `~/.zenpie/data/gateway.json`:

| magpie | ZenPie (`gateway.json`) |
| --- | --- |
| Providers that have an upstream address and are not switched off (`providers.json` → `providers[]`) | `plugin_settings["provider-std"]["default"]["instances"]`, one instance per upstream endpoint |
| Hosts of those instances | `granted_hosts["provider-std"]` |
| Remote (Streamable HTTP) MCP servers that are assigned to at least one agent (`library.json` → `mcp[]`) | `mcp.servers` and `mcp.assignments` of the built-in MCP hub, plus the legacy mirror `plugin_settings["mcp-hub"]["default"]` that the host's MCP admin API reads and writes |
| Hosts of those servers | `granted_hosts["mcp-hub"]` |

**Providers.** A ZenPie instance speaks exactly one protocol, while magpie presets usually list several endpoints (OpenAI-compatible, Anthropic-compatible, Gemini native). Each distinct endpoint becomes its own `provider-std` instance: the first one uses magpie's id normalized to Desktop's lowercase slug rules, the others get the endpoint appended (`deepseek`, `deepseek-anthropic`). The configured shape is preserved: Desktop arrays stay arrays (`{id, label, protocol, base_url}`), while legacy object maps stay objects so `provider-std` 1.0.1 can still read every existing and imported instance; extra fields are kept. Addresses are rewritten the way `provider-std` expects (it appends the gateway path itself): `…/v1` is trimmed from OpenAI-compatible bases, Anthropic-compatible bases are reduced to their root, and a Gemini native base `…/v1beta` becomes the built-in `…/v1beta/openai` form. OpenAI Chat/Responses addresses that do not end in `/v1` or `/v1beta/openai` (for example GLM `…/api/paas/v4` or Ark `…/api/v3`) are skipped and logged, because `provider-std` would otherwise insert an extra `/v1`. Invalid addresses, non-`http`/`https` URLs, userinfo, loopback, query strings and fragments are also left out so credentials cannot leak into a base URL.

**MCP servers.** Each server is written the same way the Desktop writes a manually added one (`source: {"kind": "manual"}`), with an assignment that keeps magpie's agent targeting. IDs follow the host's `generate_server_id` rule (`mcp-<slug>`); names with no ASCII letters or digits (for example `飞书文档`) use the URL host instead of being skipped. magpie and the official `agent-*` adapters use the same agent ids (`claude`, `codex`, `dsh`, `opencode`, `pi`, `zed`); agents ZenPie has no adapter for are dropped from the target list.

Both representations are written on purpose. `zenpied`'s MCP admin API (add / edit / delete a server) reads and writes only the legacy mirror and then overwrites the first-class `mcp` section from it, while config load migrates in the other direction only when the first-class section is empty. Writing just one of the two would leave imported servers uneditable on the MCP page and drop them the next time any server is added. Ids stay inside the host's 64-character limit, labels are cleaned the way the host cleans them, and the reserved built-in ids (`web_search`, `fetch`) are never taken.

**Merging is additive.** Nothing the user already has is replaced:

- An endpoint that an existing instance already points at is not imported again (while `instances` is unset, the three built-in providers count as existing and are written out explicitly, because `provider-std` stops providing them once `instances` is non-empty). The same holds across magpie providers: two of them pointing at one endpoint yield one instance.
- An id that is taken by a different endpoint gets `-2`, `-3`, … appended.
- An MCP server whose normalized URL already exists is skipped, matching Desktop manual-add behavior; a different URL with the same name is kept and receives an ID suffix. Existing servers and assignment records are preserved, including the ones that only the legacy mirror still has.
- Host grants are only ever appended.
- Importing a second time produces no change.
- `active_plugins` is never touched: `provider-std` stays enabled or disabled as the user set it.

## What Is Not Imported

- **Secrets of any kind**: provider API keys (including multi-key lists), cloud access keys (`accessKeyID` / `secretAccessKey` / `sessionToken` / `keyAccessKeys`), custom provider request headers, MCP authentication headers, OAuth apps, and magpie's own MCP sign-ins (`mcp-signins.json`, which holds tokens and is never read). `gateway.json` stores KeyPool secrets as `enc:v1:` ciphertext that the host decrypts on load (fail-closed), and the plugin has no access to the master key, so writing plaintext would stop `zenpied` from starting. Add them after importing in **Models & Routing** and on the **MCP** page; the plugin lists every entry it can tell needs one in the host log.
- **One exception, URLs**: an MCP endpoint is copied verbatim, so a token sitting in its query string is carried over. The plugin cannot tell a secret from an ordinary parameter, so it warns about every imported URL that has a query string; move such tokens into an auth header after importing.
- **MCP servers that ZenPie cannot reach or that magpie owns**: `stdio` commands and `sse` endpoints (ZenPie speaks Streamable HTTP only), magpie's own tool servers and servers bridged from a remote magpie, servers switched off or not assigned to any agent, and non-public, non-HTTPS or credential-carrying URLs.
- **Subscriptions**: providers without an upstream address are the model picks of an OAuth sign-in (ChatGPT, Claude, …) and have no `provider-std` counterpart. Accounts the user removed from magpie (`hidden`) are left out as well.
- **Authentication shapes `provider-std` cannot represent**: Azure OpenAI (`api-key` rather than Bearer) and Anthropic endpoints that magpie learned accept only Bearer (`authHeader: "bearer"`). They are skipped and named in the host log instead of creating entries that cannot authenticate.
- **Model picks, routing groups, web search APIs, profiles, and app preferences.**

## How to Run It

A plugin can only get a confirmed write through the Agent sync flow, so the import runs from there:

1. Install and enable the plugin, then open **Agent Access** in ZenPie Desktop. The plugin is listed as an entry named **Import from magpie**.
2. Click **Preview Diff** on that entry. The dialog shows the exact line-by-line change of `gateway.json`; confirm it to apply (a rollback snapshot is taken first).
3. **Restart ZenPie right away.** `zenpied` reads `gateway.json` only at startup, and every config change it saves before a restart overwrites the import with its in-memory copy.
4. Add the API keys and MCP auth headers that stayed behind.

Things to know about the entry:

- The model, rule, and skill controls of the Agent sync flow do not apply to it, and previewing a Diff makes the Desktop issue a gateway API key for the entry as it does for every agent plugin. The plugin does not use that key.
- **Unbind** is not supported: imported entries are indistinguishable from manually added ones. Use **Rollback** on the entry's sync record instead.
- The file lives at `~/.zenpie/data/gateway.json`. With `ZENPIE_HOME` or a portable data directory it is elsewhere, and the plugin refuses to import instead of creating a partial config there.
- The plugin writes MCP servers into the built-in hub's config. An override plugin installed in the exclusive `mcp` slot reads its own settings and ignores them.
- The entry's sync record stores the hash of `gateway.json` as it was right after the import. `zenpied` rewrites the file whenever the user changes a setting, so the Desktop's drift check can be expected to flag this entry afterwards. That is harmless.

## Config Files & Formats

| Virtual Path | Access | Purpose |
| --- | --- | --- |
| `$CONFIG_DIR/magpie/providers.json`, `~/.config/magpie/providers.json` | Read | magpie's providers (`$XDG_CONFIG_HOME` first, the same order magpie reads them in) |
| `$CONFIG_DIR/magpie/library.json`, `~/.config/magpie/library.json` | Read | magpie's MCP servers |
| `~/.zenpie/data/gateway.json` | Read and write (`EditStructured`, `jsonc`) | Providers, host grants, and MCP servers |

A magpie file that is missing means there is nothing to import from it; when both are missing the host log says so, because a portable magpie keeps its config beside the executable and the plugin cannot reach it. A file that does not parse (damaged, or larger than the 8 MiB read limit and therefore truncated by the host) is reported as an error instead of being imported as empty.

Known limits: a Gemini-native base on a host other than Google is rewritten to the OpenAI-compatible `…/v1beta/openai` form, which only works if that relay serves both; the host log names every such provider.

## Capabilities & Safety

- **No network, no bus, no storage**: `http_allow_hosts = []`, `use_slots = []`, `storage = false`. `probe_binaries = ["magpie"]` only locates the binary on `PATH`.
- **`agent_paths` is broader than that of an agent adapter**: besides the two magpie files it names `~/.zenpie/data/gateway.json`, which is the only file the plugin writes and the one place a plugin can hand config to the gateway. The write goes through the host like any other `SyncPlan`: `zenpie-agent` re-checks the path against the whitelist, takes a snapshot, shows the Diff, and applies the edit format-preservingly. The plugin refuses to run unless the file already exists with `schema_version: 1`, so it can never produce a `gateway.json` that `zenpied` would reject.
- **Additive only**: see the merging rules above. The Diff only ever adds entries.
- **Detection** is read-only through `host-local-probe`.
- **Not built on `zenpie_plugins_kit::agent_plugin!`**: that macro generates the 4D config-sync adapter shape (detect / plan-sync / plan-unsync over a `Profile` of structured configs, rules and skills). This plugin is a one-shot importer into `gateway.json`, so it exports the same ABI entry points by hand; the whitelist self-check the macro generates is covered by `tests/wasm.rs` against the host's real `resolve_for_write`.
