# Standard Model Providers (`provider-std`)

Multi-instance standard LLM provider bundle for ZenPie (`slot = "provider"`, `cardinality = "multi"`). Runs inside `zenpie` with lazy activation (`activation = "lazy"`) and appears in the fixed **Providers** workspace alongside any community or subscription provider plugins.

## Overview

`provider-std` implements ZenPie's `provider` WIT interface (`list-providers`, `authorize`, `finish`, `refresh`, `models`, `call`, `quota`) and exports **three distinct protocol modules** from a single pure-Rust Wasm package:

| Module | Endpoint Host | Protocol |
| --- | --- | --- |
| `openai` | `api.openai.com` | OpenAI Responses / Chat Completions API (`openai`) |
| `anthropic` | `api.anthropic.com` | Anthropic Messages API (`anthropic`) |
| `gemini` | `generativelanguage.googleapis.com` | Google Gemini Native GenerateContent API (`gemini`, `x-goog-api-key`) & OpenAI-compat (`openai`) |

### Key Capabilities

- **Multi-key `KeyPool` scheduling (`SettingType::KeyPool`) & custom instances**: Configure multiple encrypted API keys per built-in (`openai`, `anthropic`, `gemini`) or custom OpenAI/Anthropic/Gemini-compatible instance with `random`, `round_robin`, or `failover` selection, per-key health probes, and automatic cooldown on `429`/`5xx` responses.
- **Live upstream model discovery (`provider.models`)**: Fetches live model catalogs across OpenAI/Anthropic (`/models` `data[]`), Gemini OpenAI-compat, and Gemini native (`/v1beta/models` `models[]` with `x-goog-api-key`), normalizing model IDs, `web_search` capabilities, image/video `output_modalities` (`dall-e-*`, `gpt-image-*`, `sora-*`, `imagen-*`, `veo-*`, and multimodal Gemini `*-image` / `nano-banana` models as `["text", "image"]`), and protocol tags (`images`/`videos` isolated from chat protocols).
- **Canonical media generation & video streaming (`provider.call`)**: Accepts `POST /v1/images/generations`, `POST /v1/images/edits`, `POST /v1/videos`, `GET /v1/videos/{id}`, and `GET /v1/videos/{id}/content`. OpenAI-compatible instances pass through directly; Gemini instances translate Imagen (`:predict`), Gemini multimodal image models (`:generateContent`), and Veo (`:predictLongRunning` / `GET /v1beta/{op}`) with zero-copy `BodyHandle` video streaming.
- **Zero-copy streaming pass-through & native header preservation**: Returns the host `BodyHandle` from `http-send` directly to `zenpie`'s `axum` inference plane with minimal latency overhead, stripping only gateway credentials and hop-by-hop headers while preserving the native agent's `User-Agent` and protocol headers verbatim.
- **Host-enforced allowlist with explicitly confirmed intranet access**: Outbound traffic uses the host's pure-Rust `reqwest` client and requires a manifest or runtime-granted host allowlist. `allow_private_network = true` supports custom Ada/vLLM/corporate endpoints whose DNS resolves to RFC1918 or IPv6 ULA addresses. Loopback, link-local, CGNAT, and cloud metadata addresses remain blocked; this capability requires explicit user confirmation during install/update. Redirects remain disabled.
- **Declarative UI (`zenpie-decl 1.1`)**: Exposes `config_schema`, `presets` templates (OpenAI, Anthropic, Gemini builtins plus DeepSeek, OpenRouter, SiliconFlow, and Ollama quick templates), live `StatusView`, `list_presets` action, and `test_connection` action. Also declares `supports_custom_instances: true` and `default_base_url` in `list-providers`.

## Manifest Summary

| Field | Value |
| --- | --- |
| Slot / Cardinality | `provider` / `multi` |
| Exported Modules | `openai`, `anthropic`, `gemini` |
| Runtime Host | `zenpie` |
| Backend / Activation | `wasm` (`wasm32-unknown-unknown`) / `lazy` |
| UI Layout | `master_detail` (aggregated in **Providers**) |
| Capabilities | `http_allow_hosts = ["api.openai.com", "api.anthropic.com", "generativelanguage.googleapis.com"]`, `allow_private_network = true`, `storage = false` |
| Limits | `call_timeout_ms = 600000` (matches the gateway's 600 s per-request budget; the host clamps it to its own maximum) |

## Build & Install

```bash
cargo xtask build
cargo xtask check
zenpie plugins pack providers/std
zenpie plugins install --dev providers/std
```
