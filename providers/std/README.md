# Standard Model Providers (`provider-std`)

Multi-instance standard LLM provider bundle for ZenPie (`slot = "provider"`, `cardinality = "multi"`). Runs inside `zenpied` with lazy activation (`activation = "lazy"`) and aggregates into the fixed **Models & Routing** workspace alongside any community or subscription provider plugins.

## Overview

`provider-std` implements ZenPie's `provider` WIT interface (`list-providers`, `authorize`, `finish`, `refresh`, `models`, `call`, `quota`) and exports **three distinct protocol modules** from a single pure-Rust Wasm package:

| Module | Endpoint Host | Protocol |
| --- | --- | --- |
| `openai` | `api.openai.com` | OpenAI Responses / Chat Completions API (`openai`) |
| `anthropic` | `api.anthropic.com` | Anthropic Messages API (`anthropic`) |
| `gemini` | `generativelanguage.googleapis.com` | Google Gemini Native GenerateContent API (`gemini`, `x-goog-api-key`) & OpenAI-compat (`openai`) |

### Key Capabilities

- **Multi-key `KeyPool` scheduling (`SettingType::KeyPool`) & custom instances**: Configure multiple encrypted API keys per built-in (`openai`, `anthropic`, `gemini`) or custom OpenAI/Anthropic/Gemini-compatible instance with `random`, `round_robin`, or `failover` selection, per-key health probes, and automatic cooldown on `429`/`5xx` responses.
- **Live upstream model discovery (`provider.models`)**: Fetches live model catalogs across OpenAI/Anthropic (`/models` `data[]`), Gemini OpenAI-compat, and Gemini native (`/v1beta/models` `models[]` with `x-goog-api-key`), normalizing model IDs, capabilities, and protocol tags.
- **Zero-copy streaming pass-through & native header preservation**: Returns the host `BodyHandle` from `http-send` directly to `zenpied`'s `axum` inference plane with minimal latency overhead, stripping only gateway credentials and hop-by-hop headers while preserving the native agent's `User-Agent` and protocol headers verbatim.
- **Host-enforced allowlist with explicitly confirmed intranet access**: Outbound traffic uses the host's pure-Rust `reqwest` client and requires a manifest or runtime-granted host allowlist. `allow_private_network = true` supports custom Ada/vLLM/corporate endpoints whose DNS resolves to RFC1918 or IPv6 ULA addresses. Loopback, link-local, CGNAT, and cloud metadata addresses remain blocked; this expanded capability requires ZenPie v0.4.3+ and user confirmation during install/update. Redirects remain disabled.

## Instance Configuration

ZenPie Desktop writes custom instances as an array of `{id, label, protocol, base_url}` records. Version 1.0.2 also remains compatible with the legacy object map keyed by instance ID, whose values use `{kind, base_url}`. Missing or empty `instances` keeps the three built-in providers; any non-empty configuration replaces that default set.

## Manifest Summary

| Field | Value |
| --- | --- |
| Slot / Cardinality | `provider` / `multi` |
| Exported Modules | `openai`, `anthropic`, `gemini` |
| Runtime Host | `zenpied` |
| Backend / Activation | `wasm` (`wasm32-unknown-unknown`) / `lazy` |
| UI Layout | `master_detail` (aggregated in **Models & Routing**) |
| Capabilities | `http_allow_hosts = ["api.openai.com", "api.anthropic.com", "generativelanguage.googleapis.com"]`, `allow_private_network = true`, `storage = false` |

## Build & Install

```bash
cargo xtask build
cargo xtask check
zenpied plugins pack providers/std
zenpied plugins install --dev providers/std
```
