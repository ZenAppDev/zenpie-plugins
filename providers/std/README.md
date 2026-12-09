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

- **Multi-key `KeyPool` scheduling (`SettingType::KeyPool`)**: Configure multiple encrypted API keys per provider with `random`, `round_robin`, or `failover` selection, per-key health probes, and automatic cooldown on `429`/`5xx` responses.
- **Zero-copy streaming pass-through & native header preservation**: Returns the host `BodyHandle` from `http-send` directly to `zenpied`'s `axum` inference plane with minimal latency overhead, stripping only gateway credentials and hop-by-hop headers while preserving the native agent's `User-Agent` and protocol headers verbatim.
- **Strict host-enforced allowlist**: Outbound traffic is routed through the host's pure-Rust `reqwest` client and restricted strictly to `api.openai.com`, `api.anthropic.com`, and `generativelanguage.googleapis.com`.

## Manifest Summary

| Field | Value |
| --- | --- |
| Slot / Cardinality | `provider` / `multi` |
| Exported Modules | `openai`, `anthropic`, `gemini` |
| Runtime Host | `zenpied` |
| Backend / Activation | `wasm` (`wasm32-unknown-unknown`) / `lazy` |
| UI Layout | `master_detail` (aggregated in **Models & Routing**) |
| Capabilities | `http_allow_hosts = ["api.openai.com", "api.anthropic.com", "generativelanguage.googleapis.com"]`, `storage = false` |

## Build & Install

```bash
cargo xtask build
cargo xtask check
zenpied plugins pack providers/std
zenpied plugins install --dev providers/std
```
