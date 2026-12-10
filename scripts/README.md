# One-time magpie → ZenPie migration (`scripts/magpie-migrate.sh`)

[简体中文](README-ZH.md)

A self-contained `curl | sh` migration tool. It imports provider endpoints, provider API keys, and remote MCP servers from magpie through the running local `zenpied` admin API. No agent plugin or host modification is required, and changes take effect without restarting ZenPie.

## Requirements

- macOS or Linux with `python3` (standard library only; no pip packages).
- ZenPie Desktop or `zenpied` running locally.
- `provider-std` 1.0.2 or later, enabled. The script refuses older versions because they cannot read Desktop-style instance arrays.

- magpie configuration under `$XDG_CONFIG_HOME/magpie` or `~/.config/magpie`.
- A local admin key, taken from `ZENPIE_ADMIN_KEY` or `~/.zenpie/data/desktop-admin.key` (created by ZenPie Desktop).

> provider-std 1.0.2 is not yet in the public registry. This script is for users who have that version installed (for example from a development build); general availability should be aligned with its release.

## Usage

Preview without writing (the default):

```bash
curl -fsSL https://raw.githubusercontent.com/ZenAppDev/zenpie-plugins/main/scripts/magpie-migrate.sh | sh -s -- --dry-run
```

If the built-in MCP hub is disabled or an external `mcp` plugin is active, MCP servers are skipped with a note while provider migration continues. Use `--skip-mcp` to skip MCP explicitly.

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
| `MAGPIE_CONFIG_DIR` | Optional magpie config directory. |
| `XDG_CONFIG_HOME` | Used before `~/.config` for magpie files. |

Dry-run lists each new instance (`id`, `protocol`, full `base_url`), each KeyPool and key count, and each MCP server with its first path segment, redacted remaining path/query values and assigned agents. Skipped MCP servers are grouped by reason; a server with several problems appears under each matching reason.

## What is migrated

- Provider endpoints that can be represented by `provider-std`: OpenAI Chat/Responses bases ending in `/v1` or `/v1beta/openai`, Anthropic bases, and Gemini native bases. Azure `api-key` authentication, Bearer-only Anthropic endpoints, and bases that would gain an extra `/v1` are skipped and reported.
- The main provider API key and active entries in `keys[]`, including supported labels, weights, and priorities. Keys bound to another protocol, disabled keys, temporarily disabled keys, and plan-specific keys are skipped.
- Remote Streamable HTTP MCP servers and their current static `headers`. The host creates the server, assignments, host grants, and encrypted auth-header pools in one request.
- Existing instances, custom labels/protocol fields, host grants, and MCP assignments are preserved. Repeated runs do not duplicate endpoints, keys, or MCP servers. An interrupted run resumes keys for instances with the same generated ID or a migration marker; key deduplication uses the secret fingerprint rather than the full label.

Not migrated: OAuth apps, subscription sign-ins, `mcp-signins.json`, extra MCP `accounts[]`, AWS SigV4/cloud credentials, model picks, routing groups, search APIs, and app preferences. Provider models are refreshed with `sync_routes=false`, so existing routes are not changed.

## Security

- Dry-run performs only `GET` requests.
- Secrets are sent only to the local admin API and encrypted by `zenpied` with the local `MasterKey`; no plaintext key is written to `gateway.json`.
- Admin keys and secrets are never printed, included in process arguments, or sent through environment HTTP proxies. Errors are redacted before display.
- Remote admin URLs require `--allow-remote-admin`; use an SSH tunnel or HTTPS when administering another machine.
- `curl | sh` executes remote code. For production use a commit-pinned script URL and verify its SHA-256 before execution.
- Provider base URLs are shown in full because provider import rejects query strings, fragments and userinfo. MCP URLs are migrated verbatim; dry-run shows only the first path segment and hides the remaining path and query values. Tokens in hidden URL portions are still carried into ZenPie, so move them into an auth header after importing.

The script does not create a rollback snapshot. Export a ZenPie configuration snapshot before applying if you need a full rollback. A failed run may leave already imported entries in place; fix the reported cause and rerun the same command to resume. Key writes are idempotent by fingerprint, and an interrupted run before the KeyPool step will add the missing keys on the next run.

## Test

```bash
python3 scripts/test-magpie-migrate.py
```

The integration test starts a fake local admin API and verifies dry-run zero writes, provider/multi-key migration, MCP auth headers, legacy object preservation, redaction, repeat-run idempotency, interrupted-run resume, PTY confirmation and detailed skip/refresh reports.
