# Request Redaction (`middleware-redact`)

`middleware-redact` is a ZenPie `middleware` slot plugin with `cardinality = "multi"` and lazy activation. It runs inside `zenpie` on the inference surface. Before a request goes to a model provider, it replaces sensitive values in the request body with placeholders and puts the real values back into the model's reply. The provider and anyone who reads the request in transit therefore see placeholders instead of your keys, contact details, and machine addresses.

## How it works

On the way out, recognizable secrets and identifiers become placeholders such as `{{SECRET_xxxxxxxx}}`. Human names and your own custom words become made-up letter-only words of similar length, so a file path still reads as a path. A short instruction is added to the system prompt asking the model to copy placeholders and made-up words exactly as they appear. On the way back, placeholders and made-up words are replaced with the original values in both plain JSON replies and streaming (SSE) replies, including tool-call arguments.

The plugin replaces these kinds of content: API keys and tokens, email addresses, phone numbers, mainland China ID card numbers, user names taken from home-directory paths, host names you list by hand, IP addresses, MAC addresses, words you list by hand, and text matched by your own regular expressions. The exact matching rules for each kind are defined by `Kind::ALL` in [`src/redact.rs`](src/redact.rs). The settings keys and their defaults are defined in [`src/lib.rs`](src/lib.rs).

Some details matter for trust:

- User names found in home paths are remembered in plugin storage on this machine only, so a later request that mentions the bare name is covered too. Person names are not detected.
- When two matches overlap, one placeholder covers the union of both matches, so no part of either value is left behind. Placeholder-shaped text already in the request is never replaced again, so placeholders are never nested inside placeholders.
- Thinking blocks that carry a signature or encrypted content are neither rewritten nor restored, because the upstream provider verifies them.

## Why HMAC placeholders, and why the field cache

A placeholder is the first part of an HMAC-SHA256 of the original value, computed with a key this plugin owns. HMAC is one-way, so a placeholder does not reveal the value it stands for, but the same value always produces the same placeholder in every request. That consistency matters: the model can refer to the same key or address across turns and get the same placeholder back, and restoring only needs the current request's mapping. The key is created on the first run and kept in the plugin's own storage. How it is created is explained under Limitations.

Restoring uses only the mapping built for the current request, because each Agent request resends the whole conversation. That mapping is never written to disk. It is encrypted with the plugin key (AES-256-GCM-SIV, with `request_id` as associated data) and carried in `ctx.middleware_meta["middleware-redact"]` together with the per-type replacement counts, so the reply can be restored on whichever Wasm instance handles it. If the sealed mapping does not fit the host's 64 KiB meta limit, it stays in instance memory instead. No original values or placeholders appear in meta or logs.

Because every Agent request resends the whole conversation, long text fields are cached per Wasm instance. The cache key is an HMAC of the field text together with a fingerprint of the current settings (type switches, host names, custom words and patterns, remembered user names). A hit means the field is not scanned again, and its placeholder entries merge into the current request's mapping. The cache is cleared whenever the settings fingerprint changes, lives only in instance memory, and never reaches plugin storage, meta, or logs. A request served by another instance starts with an empty cache.

## Configuration

Module `default` takes effect from the next request. Every type is on unless you set it to `false`. Three settings take your own lists: `hostnames`, `custom_words`, and `custom_patterns`. A complete settings example is in the doc comment at the top of [`src/lib.rs`](src/lib.rs). The recommended pipeline entry disables the request on error rather than sending it unredacted:

```json
{"plugin_id": "middleware-redact", "enabled": true, "surfaces": ["inference"], "on_error": "fail_closed", "timeout_ms": 5000}
```

With `fail_closed`, if this plugin fails, the request is rejected instead of being sent upstream unredacted. The recommended larger timeout leaves headroom for very long conversations: the whole request is scanned inside Wasm, so a conversation close to the host's 16 MiB rewrite limit takes noticeably longer than a short one.

### Custom patterns

`custom_patterns` is a list of regular expressions in the [`regex`](https://docs.rs/regex) crate syntax. Matching runs in linear time, so no pattern can hang a request. Unicode-aware classes such as `\w`, `\d`, `\s`, and `(?i)` work. Look-around and backreferences are not supported.

- With a capture group, only group 1 is replaced, so `password=(\S+)` keeps `password=` and replaces the value. Without a group, the whole match is replaced.
- Matches shorter than 3 characters are skipped.
- Patterns have count, length, and compiled-size limits, defined in [`src/redact.rs`](src/redact.rs). Exceeding them makes the pattern invalid, not the request slow.
- If any pattern is invalid while the `custom_pattern` type is on, every inference request is rejected with HTTP 400 (`middleware_redact_invalid_pattern`), whatever the pipeline error policy is. The error, the log line, and the settings page give only the pattern's position and the error category, never the pattern text, so a broken secret-shaped pattern is not echoed back.

### Trying it out

The settings page has a test action that redacts a sample text and restores it, showing the original, redacted, and restored text side by side with the list of replacements. Nothing is stored. There is also an action that clears the remembered user names from plugin storage.

## Limitations

- Covers the Anthropic, OpenAI Chat Completions, OpenAI Responses, and Gemini inference surfaces. The MCP surface is passed through unchanged.
- The host has no random-number import yet, so the key is derived on the first run from the host-generated `request_id` (about 96 random bits) and the first request body. When a client sends its own `X-Zenpie-Request-Id`, the randomness in that request comes from the client.
- A Gemini `streamGenerateContent` reply without `alt=sse` arrives as one JSON array, so it is restored only after the whole array arrives, not incrementally.
- If the first two requests this plugin ever handles arrive at the same time, each may create its own key. The last one written to storage wins, and the other request's reply may come back with placeholders left in it.
- Each streamed reply keeps one Wasm instance busy until it ends, and the host allows 8 instances per plugin.
- When a request body is rewritten, JSON object keys are written back in sorted order.
