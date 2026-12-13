# Request Redaction (`middleware-redact`)

Official ZenPie `middleware` plugin (`slot = "middleware"`, `cardinality = "multi"`, `activation = "lazy"`). Runs inside `zenpie` on the inference surface and keeps secrets, personal contact data and machine-identifying values out of requests sent to model providers.

## How It Works

1. **`on-request`**: before a request leaves the gateway, sensitive values in the request body are replaced:
   - secrets, tokens, e-mail addresses, phone numbers, ID card numbers, host names, IP and MAC addresses and custom regex matches become `{{KIND_xxxxxxxx}}` placeholders (`SECRET`, `EMAIL`, `PHONE`, `IDCARD`, `HOSTNAME`, `IP`, `MAC`, `CUSTOM`; 8 lowercase letters or digits);
   - user names and custom words become made-up letter-only words of similar length, so paths still read as paths.
   A short instruction is appended to the system prompt asking the model to copy placeholders and made-up words exactly (Anthropic `system`, OpenAI Chat Completions first `system`/`developer` message or a new one, OpenAI Responses `instructions`, Gemini `systemInstruction`).
2. **`on-response`**: placeholders and made-up words are turned back into the original values, so the Agent sees real values. Non-streaming JSON and SSE streams are both handled. Streams are rewritten chunk by chunk through `body-new-pipe`: when a placeholder is split across stream events, the possible prefix is held back and joined with the next event; tool-call arguments (`input_json_delta`, `function.arguments`, Responses `function_call_arguments`, Gemini `functionCall.args`) are restored with JSON escaping. Inserting a held-back tail into a Responses stream shifts the `sequence_number` of later events so the numbers stay consecutive.

Placeholders are an HMAC-SHA256 of the original value under a random key owned by this plugin, so the same value always maps to the same placeholder across requests. The key is created on first run and kept in the plugin's own storage.

Restoring only uses the mapping built for the current request (each Agent request carries the whole conversation). That mapping is never written to disk: it is encrypted with the plugin key (AES-256-GCM-SIV, `request_id` as associated data) and carried in `ctx.middleware_meta`, so `on-response` can open it on whichever Wasm instance it runs. If the sealed mapping does not fit the 64 KiB meta limit it stays in instance memory instead.

Because every Agent request resends the whole conversation, text fields of 256 bytes or more are cached per Wasm instance: the key is an HMAC under the plugin key of the settings fingerprint (switches, `hostnames`, `custom_words`, `custom_patterns`, known user names) plus the field text, and the value is the replaced text with the placeholder entries that field used. On a hit the field is not scanned again and its entries are merged into the current request's mapping. The cache holds at most 32 MB per instance (least recently used entries are evicted), is cleared whenever the fingerprint changes, and lives only in instance memory: it never reaches plugin storage, `middleware_meta` or logs. A request served by another instance of the plugin starts with an empty cache.

Thinking blocks (Anthropic `thinking` / `redacted_thinking`, OpenAI Responses `reasoning` items and any `encrypted_content`, Gemini `thought` parts) are neither rewritten nor restored, because they carry signatures or encrypted content that upstream verifies.

## What Is Detected

| Type (`types.*`) | Matches | Replaced with |
| --- | --- | --- |
| `secret` | `sk-` keys (OpenAI, Anthropic `sk-ant-`, OpenRouter, DeepSeek…), GitHub `ghp_`/`gho_`/`ghu_`/`ghs_`/`ghr_`/`github_pat_`, GitLab `glpat-`, Slack `xox?-`, Hugging Face `hf_`, Google `AIza`, AWS `AKIA`/`ASIA` access key IDs and `aws_secret_access_key` values, `Bearer` tokens, JWTs | `{{SECRET_xxxxxxxx}}` |
| `email` | common addresses, including git author lines (`Name <email>`) and noreply addresses; not `icon@2x.png`, `pkg@1.2.3` or scp-style `git@host:path` | `{{EMAIL_xxxxxxxx}}` |
| `phone` | mainland China mobile numbers (`1[3-9]` + 9 digits, optional `+86`/`86` prefix, optional space or hyphen between the 3-4-4 groups) and international numbers starting with `+` and a country code (10–15 digits, spaces, hyphens or parentheses between groups); digit runs touching other letters or digits, decimals, versions and timestamps are kept | `{{PHONE_xxxxxxxx}}` |
| `idcard` | 18-digit mainland China resident ID numbers (last character a digit or `X`/`x`) with a valid birth date in digits 7–14 and a valid GB 11643 check digit; numbers inside longer digit or letter runs are kept | `{{IDCARD_xxxxxxxx}}` |
| `username` | user names found in home-directory paths (`/Users/<name>`, `/home/<name>`, `C:\Users\<name>`, WSL `/mnt/c/Users/<name>`), plus the same name standing alone (for example the owner column of `ls -la`) | letter-only word |
| `hostname` | entries of `hostnames`, whole-word, case-sensitive | `{{HOSTNAME_xxxxxxxx}}` |
| `ip` | IPv4 and IPv6, private and public; loopback (`127.0.0.0/8`, `::1`) and unspecified (`0.0.0.0`, `::`) addresses are kept | `{{IP_xxxxxxxx}}` |
| `mac` | six two-digit hex groups separated consistently by `:` or `-`; longer chains (IPv6, more groups), times, UUIDs and hashes are kept, as are `00:00:00:00:00:00` and `ff:ff:ff:ff:ff:ff` | `{{MAC_xxxxxxxx}}` |
| `custom` | entries of `custom_words`, whole-word, case-sensitive | letter-only word |
| `custom_pattern` | matches of `custom_patterns` (see below) | `{{CUSTOM_xxxxxxxx}}` |

User names found in paths are remembered in plugin storage (at most 8, local only) so a later request that only mentions the bare name is still covered. Names shorter than 3 characters are only replaced inside home-directory paths. Person names are not detected.

When two matches overlap, the one that starts first (the longer one on a tie, a built-in type on an exact tie) decides the type and the replaced range is the union of both, so there is exactly one placeholder and no part of either value is left behind. Placeholder-shaped text already in the request (for example one the model altered in an earlier turn) is never replaced again, so placeholders are never nested.

`ctx.middleware_meta["middleware-redact"]` holds the replacement count per type (`replaced`) and the sealed mapping (`sealed`); no original values or placeholders appear in meta or logs. Placeholders the model altered, or that are missing from the current request's mapping, are passed through unchanged and only their count is logged together with the `request_id`.

## Configuration

Module `default` (changes apply to the next request):

```json
{
  "types": {
    "secret": true, "email": true, "phone": true, "idcard": true, "username": true,
    "hostname": true, "ip": true, "mac": true, "custom": true, "custom_pattern": true
  },
  "hostnames": ["build-07.corp.example"],
  "custom_words": ["Nebulon"],
  "custom_patterns": ["password=(\\S+)", "ACME-\\d{4,}"]
}
```

Every type is on unless set to `false`. Recommended pipeline entry in `gateway.json`:

```json
{"plugin_id": "middleware-redact", "enabled": true, "surfaces": ["inference"], "on_error": "fail_closed", "timeout_ms": 5000}
```

`fail_closed` guarantees an unredacted request is never sent upstream if the plugin fails. The whole request is scanned inside Wasm: a 1.3 MB conversation takes about 0.25 s on a release `zenpie` without custom patterns and about 0.5 s with 10, so the 2000 ms default is enough for typical sessions; the example above leaves headroom for busy machines and for requests near the 16 MiB rewrite limit.

### Custom patterns

`custom_patterns` is a list of regular expressions in [`regex`](https://docs.rs/regex) crate syntax (linear-time matching, so no pattern can hang a request; `\w`, `\d`, `\s`, `\b` and `(?i)` are Unicode-aware; `\p{..}` classes other than those, look-around and backreferences are not supported).

- With a capture group only group 1 is replaced: `password=(\S+)` keeps `password=` and replaces the value. Without a group the whole match is replaced.
- Matches shorter than 3 characters are skipped.
- At most 32 patterns, each at most 512 characters and at most 1 MiB once compiled (Unicode classes with large repetitions such as `\w{200}` exceed this; use `[A-Za-z0-9_]{200}` instead). Only text fields are scanned; signed thinking blocks and binary content are left alone, like every other type.
- If any pattern is invalid (syntax error, compiled size over the limit, or over the count or length limit) while `custom_pattern` is on, every inference request is rejected with HTTP 400 (`middleware_redact_invalid_pattern`), whatever the pipeline `on_error` policy is. The error, the log line and the settings page give the pattern's position and the error category only, never the pattern text.
- Cost on a release `zenpie`, 10 patterns: a 1.3 MB conversation of 700 messages took 0.5 s on the first request and 0.12–0.14 s in later rounds that only add a few messages (field cache hits); a single 1.3 MB text field took 0.33 s the first time and 0.09 s when cached. A request served by another instance of the plugin, or the first one after a settings change, pays the first-request cost again.

### Declarative UI (`zenpie-decl 1.1`)

- **`config_schema`**: Exposes all 10 redaction type switches (`type_*` / `types.*`), `hostnames`, `custom_words`, and `custom_patterns` directly in ZenPie Desktop.
- **`status` (`StatusView`)**: Displays enabled rule counts, remembered username count, cumulative request/replacement counters, per-kind hit summary (aggregate counts only, never raw secrets), and invalid-regex `notices` without leaking raw pattern text.
- **`actions`**:
  - `test_redact` (`multiline_text` input with built-in demo sample): dry-run redaction and restoration roundtrip returning `original_text`, `redacted_text`, `restored_text`, sorted `replacements` diff entries, and a generic `decl` (`zenpie_decl::DeclNode::Section` with `KeyValue` roundtrip views + `Table` replacement rows) without storing secrets.
  - `clear_known_users` (`danger` + confirmation): wipes remembered local usernames from plugin storage.

## Capabilities & Safety

| Capability | Value | Why |
| --- | --- | --- |
| `http_allow_hosts` | `[]` | No network access |
| `use_slots` | `[]` | No cross-plugin calls |
| `storage` | `true` | Plugin HMAC key (`hmac-key`) and remembered user names (`usernames.json`); no placeholder-to-original table is stored |

## Limitations

- Covers `/v1/messages`, `/v1/chat/completions`, `/v1/responses` and Gemini `generateContent` / `streamGenerateContent`; the MCP surface is passed through.
- The host has no random-number import yet, so the key is derived on first run from the host-generated `request_id` (about 96 random bits) and the first request body. When a client sends its own `X-Zenpie-Request-Id`, that entropy comes from the client.
- Gemini `streamGenerateContent` without `alt=sse` returns one JSON array; it is restored after the whole array arrives instead of incrementally.
- If the first two requests ever handled arrive at the same time, each may create a key; the last one written to storage is kept, and the other request's response may come back with placeholders.
- Each streamed response keeps one Wasm instance busy until it ends; the host allows 8 instances per plugin.
- When a request body is rewritten, JSON object keys are re-serialized in sorted order.
