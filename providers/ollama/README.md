# Ollama (`provider-ollama`)

This is a ZenPie model provider plugin (`slot = "provider"`, `activation = "lazy"`; see [plugin.toml](plugin.toml)). It runs in ZenPie and connects to an Ollama server you run yourself, on your LAN or at `ollama.com`.

## Getting access

No key is needed for your own server. In the plugin settings, set the server address (`base_url`), for example `http://192.168.1.50:11434` for a machine on your network, or `https://ollama.com` for Ollama Cloud. Before a LAN address can be used, add its host under **Additional Allowed Hosts** (`allow_hosts`) in the settings.

A key is only needed when the server asks for one, such as Ollama Cloud or a reverse proxy that requires authentication. In that case, add the key to the Ollama KeyPool and the plugin sends it as a Bearer token.

## Usage information

This plugin provides no quota query. Ollama servers report the models they have pulled, and the plugin lists those as the available models; there is no account balance or usage window to show.

## Limits and causes

- Loopback addresses such as `127.0.0.1` and `localhost` are blocked for security reasons, so Ollama on the same machine cannot be reached that way. Start it with `OLLAMA_HOST=0.0.0.0:11434` so it listens on your LAN interface, then use the machine's LAN address (for example `http://192.168.1.50:11434`) as the server address.
- Gateway paths and upstream addresses are defined in [src/lib.rs](src/lib.rs).
