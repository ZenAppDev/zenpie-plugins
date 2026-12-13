# Standard Model Providers (`provider-std`)

This is a ZenPie model provider plugin (`slot = "provider"`, `activation = "lazy"`; see [`plugin.toml`](plugin.toml)). It runs in ZenPie and connects to the official OpenAI, Anthropic, and Google Gemini APIs, and to any third-party or local service that speaks one of those three formats.

## How to get a key or sign in

There is no sign-in. Add an API key for each built-in service, or for each custom instance, to its key pool. You can also pick one of the presets in Settings instead of typing a base URL by hand. The preset list is in [`src/lib.rs`](src/lib.rs).

## Custom services

In Settings, add an instance with an `id`, a `kind`, and a `base_url`. The `kind` must be one of three values: `openai`, `anthropic`, or `gemini`. The official services use `https://api.openai.com`, `https://api.anthropic.com`, and `https://generativelanguage.googleapis.com`. A custom host must be allowed by the host first. Private-network addresses such as a local vLLM or Ollama server need explicit confirmation when the plugin is installed or updated. See [`plugin.toml`](plugin.toml) for the declared capabilities.

## Usage information

This plugin does not provide a usage query. It reports `unsupported`.

## Limits and causes

- Gateway paths, supported protocols, and upstream URLs are defined in [`src/lib.rs`](src/lib.rs) and [`src/catalog.rs`](src/catalog.rs).
- A Gemini instance can receive both native Gemini requests and OpenAI-compatible requests. How the two forms are routed is in [`src/lib.rs`](src/lib.rs).
