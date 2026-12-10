# One-time magpie → ZenPie migration (`scripts/magpie-migrate.sh`)

[简体中文](README-ZH.md)

A self-contained `curl | sh` migration tool. It imports provider endpoints, provider API keys, and remote MCP servers from magpie through the running local `zenpied` admin API. No agent plugin or host modification is required, and changes take effect without restarting ZenPie.

## Requirements

- macOS or Linux with `python3` (standard library only; no pip packages).
- ZenPie Desktop or `zenpied` running locally.
- `provider-std` (`1.0.1` or later), installed, enabled, and active. If it is waiting for permission confirmation, confirm it in ZenPie first.
- To migrate remote MCP servers, an active `mcp` slot plugin (such as `mcp-hub`). If none is active, MCP servers are skipped with a note while provider migration continues.
- magpie configuration under `$MAGPIE_CONFIG_DIR`, `$XDG_CONFIG_HOME/magpie`, or `~/.config/magpie`.
- A local admin key, taken from `ZENPIE_ADMIN_KEY` or `~/.zenpie/data/desktop-admin.key` (created by ZenPie Desktop).

## Usage

Preview without writing (the default):

```bash
curl -fsSL https://raw.githubusercontent.com/ZenAppDev/zenpie-plugins/main/scripts/magpie-migrate.sh | sh -s -- --dry-run
```

If no `mcp` slot plugin (such as `mcp-hub`) is active, MCP servers are skipped with a note while provider migration continues. Use `--skip-mcp` to skip MCP explicitly.

Apply after reviewing the summary:

```bash
curl -fsSL https://raw.githubusercontent.com/ZenAppDev/zenpie-plugins/main/scripts/magpie-migrate.sh | sh -s -- --apply --yes
```

`--yes` is required only when `/dev/tty` is unavailable. The confirmation prompt works in a real terminal and in `curl | sh`; it also shows how many instances will be created.

Options:

| Option | Meaning |
| --- | --- |
| `--dry-run` | Read and print a redacted plan; no writes (default). |
| `--apply` | Perform the migration. |
| `--yes` | Skip the interactive confirmation. |
| `--no-refresh` | Do not refresh provider models after importing keys. |
| `--skip-mcp` | Skip all MCP servers and migrate only providers. |
| `--allow-remote-admin` | Allow a non-loopback admin URL. Prefer an SSH tunnel otherwise. |
| `--version` | Print the script version. |

Environment:

| Variable | Meaning |
| --- | --- |
| `ZENPIE_ADMIN_URL` | Admin API base; defaults to `http://127.0.0.1:3626`. |
| `ZENPIE_ADMIN_KEY` | Admin key; otherwise read from the Desktop key file. |
| `ZENPIE_HOME` | ZenPie data home; defaults to `~/.zenpie`. |
| `MAGPIE_CONFIG_DIR` | Optional magpie config directory (either the directory containing `providers.json` directly, or its parent directory). |
| `XDG_CONFIG_HOME` | Used before `~/.config` for magpie files. |

Dry-run lists each new instance (`id`, `protocol`, full `base_url`), each KeyPool and key count, and each MCP server with its first path segment, redacted remaining path/query values and assigned agents. Skipped MCP servers are grouped by reason; a server with several problems appears under each matching reason.

## What is migrated

- Provider endpoints that can be represented by `provider-std` and have at least one active API key: OpenAI Chat/Responses bases ending in `/v1` or `/v1beta/openai`, Anthropic bases, and Gemini native bases (keeping `/v1beta/openai` for official Google Gemini and the native root for custom Gemini relays). Azure `api-key` authentication, Bearer-only Anthropic endpoints, IPv6 literal hosts, keyless providers, and bases that would gain an extra `/v1` are skipped and reported.
- The main provider API key and active entries in `keys[]`, deduplicated by secret fingerprint and preserving supported labels, weights, and priorities. Keys bound to another protocol, disabled keys, temporarily disabled keys, and plan-specific keys are skipped.
- Remote Streamable HTTP MCP servers and their active static `headers` (overlaying the selected `account` when set; protected transport headers are dropped with a note, and headers containing `${ENV}` placeholders are skipped and reported). The host creates the server, assignments, host grants, and encrypted auth-header pools in one request.
- Writes `provider-std` `instances` in the canonical object-map format (and migrates legacy array settings to the object format while preserving custom fields and built-in instances). Existing instances, host grants, and MCP assignments are preserved. Repeated runs do not duplicate endpoints, keys, or MCP servers. Rerunning after an interruption resumes both missing `granted-hosts` and KeyPool keys.

Not migrated: OAuth apps, subscription sign-ins, `mcp-signins.json`, inactive extra MCP `accounts[]`, provider static custom `headers`, AWS SigV4/cloud credentials, model picks, routing groups, search APIs, and app preferences. Provider models are refreshed with `sync_routes=false`, so existing routes are not changed.

## Security

- Dry-run performs only `GET` requests.
- Secrets are sent only to the local admin API and encrypted by `zenpied` with the local `MasterKey`; no plaintext key is written to `gateway.json`.
- Admin keys, secrets, and sensitive MCP URL paths/queries are never printed in plaintext, included in process arguments, or sent through environment HTTP proxies. Errors are redacted before display.
- Remote admin URLs require `--allow-remote-admin`; use an SSH tunnel or HTTPS when administering another machine.
- `curl | sh` executes remote code. For production use a commit-pinned script URL and verify its SHA-256 before execution.
- Provider base URLs are shown in full because provider import rejects query strings, fragments and userinfo. MCP URLs are migrated verbatim; dry-run shows only the first path segment and hides the remaining path and query values. Tokens in hidden URL portions are still carried into ZenPie, so move them into an auth header after importing.

The script does not create a rollback snapshot. Export a ZenPie configuration snapshot before applying if you need a full rollback. A failed run may leave already imported entries in place; per-server MCP errors are recorded in `mcp_errors` without aborting remaining servers or model refresh. Fix the reported cause and rerun the same command to resume.

## Test

```bash
python3 scripts/test-magpie-migrate.py
```

The integration test starts a fake local admin API matching the current `zenpied` and `provider-std` contracts, verifying dry-run zero writes, object-map `instances` and legacy array migration, provider/multi-key deduplication, active MCP account header overlay and protected/placeholder header handling, per-server MCP error isolation and redaction, repeat-run idempotency, interrupted-run resume (including `granted-hosts`), PTY confirmation, and preflight refusals.
