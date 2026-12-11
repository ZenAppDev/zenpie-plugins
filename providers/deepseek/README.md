# DeepSeek (`provider-deepseek`)

Official pure-Wasm ZenPie `provider` plugin for **DeepSeek** (`api.deepseek.com`).

## Features

- **Multi-protocol zero-copy passthrough**:
  - `POST /v1/chat/completions` → `https://api.deepseek.com/v1/chat/completions`
  - `POST /v1/responses` → `https://api.deepseek.com/v1/responses`
  - `POST /v1/messages` → `https://api.deepseek.com/anthropic/v1/messages`
  - `POST /v1/messages/count_tokens` → `https://api.deepseek.com/anthropic/v1/messages/count_tokens`
- **Live model catalog**: queries `/models` and enriches `deepseek-chat` and `deepseek-reasoner` metadata (including native `web_search` capability for `anthropic` and `openai_responses`).
- **Account balance quota**: queries `/user/balance` directly using your inference API Key.
- **Declarative UI (`zenpie-decl 1.1`)**: `ConfigSchema` with encrypted `Secret` KeyPool (`provider-deepseek/deepseek`), `StatusView`, and `test_connection` action.

## Installation

Install from **Plugin Marketplace** in ZenPie Desktop or via CLI:

```bash
zenpie plugins install provider-deepseek
```
