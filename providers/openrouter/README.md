# OpenRouter (`provider-openrouter`)

Official pure-Wasm ZenPie `provider` plugin for **OpenRouter** (`openrouter.ai`).

## Features

- **Zero-copy multi-protocol passthrough**:
  - `POST /v1/chat/completions` → `https://openrouter.ai/api/v1/chat/completions`
  - `POST /v1/responses` → `https://openrouter.ai/api/v1/responses`
  - `POST /v1/messages` → `https://openrouter.ai/api/v1/messages`
  - `POST /v1/embeddings` → `https://openrouter.ai/api/v1/embeddings`
  - `POST /v1/systemone` → `https://openrouter.ai/api/v1/systemone`
- **Live catalog with pricing & modality metadata**: queries `/api/v1/models`, parses per-1M USD prices, context length, vision/reasoning capabilities, native `web_search` metadata on chat models, and optional `free_only` / `models` filtering.
- **Credit balance & key quota**: queries `/api/v1/credits` (and `/api/v1/key`) for total/used/remaining USD balance and free-model daily request window.
- **Declarative UI (`zenpie-decl 1.1`)**: `ConfigSchema` (`api_key`, `app_name`, `site_url`, `free_only`, `models`), `StatusView`, and `test_connection` action.

## Installation

Install from **Plugin Marketplace** in ZenPie Desktop or via CLI:

```bash
zenpie plugins install provider-openrouter
```
