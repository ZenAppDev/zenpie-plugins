# OpenRouter (`provider-openrouter`)

This is a ZenPie model provider plugin (`slot = "provider"`, `activation = "lazy"`; see [`plugin.toml`](plugin.toml)). It runs in ZenPie and connects to OpenRouter at `openrouter.ai`.

## How to get a key

Get an API key from OpenRouter and add it to the key pool. The key must not be blank and must not contain spaces or control characters.

## Usage information

You can see the total USD credit balance and total usage. If the key has a spending limit, you can also see that limit window, such as a daily limit. The rules are in [`src/lib.rs`](src/lib.rs).

## Limits and causes

- Gateway paths and their upstream URLs are defined in [`src/lib.rs`](src/lib.rs).
- Optional settings such as `app_name`, `site_url`, `free_only`, and a model allowlist are parsed in [`src/lib.rs`](src/lib.rs).
