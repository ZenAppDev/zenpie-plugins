# DeepSeek (`provider-deepseek`)

This is a ZenPie model provider plugin (`slot = "provider"`, `activation = "lazy"`; see [plugin.toml](plugin.toml)). It runs in ZenPie and connects to DeepSeek's official API at `api.deepseek.com`.

## Getting a key

Create an API key at [platform.deepseek.com](https://platform.deepseek.com), then add it to the DeepSeek KeyPool in ZenPie.

## Usage information

You can see your account balance (DeepSeek's account balance, not a prepaid package), queried with the same inference API key. There are no time windows to show.

## Limits and causes

- Gateway paths and upstream addresses are defined in [src/lib.rs](src/lib.rs).
