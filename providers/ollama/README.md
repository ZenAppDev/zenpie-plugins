# `provider-ollama`

Official ZenPie `provider` slot plugin for self-hosted LAN/intranet and cloud **Ollama** servers.

## Features

- **Zero-auth LAN inference**: works without an API key against self-hosted Ollama servers on RFC1918 (`10.x`, `172.16–31.x`, `192.168.x`) or IPv6 ULA (`fc00::/7`) networks.
- **Optional Bearer / API Key auth**: supports Ollama Cloud (`https://ollama.com`) or authenticated reverse proxies via KeyPool `provider-ollama/ollama`.
- **Private-network preset**: declares `allow_private_network = true`; add your LAN IP or internal hostname (e.g. `192.168.1.50` or `ollama.lan`) under **Additional Allowed Hosts** (`allow_hosts`).
  - *Note*: ZenPie's Wasm sandbox intentionally blocks loopback (`127.0.0.1`, `::1`) for SSRF protection. For Ollama running on the same machine, bind it to your LAN interface (`OLLAMA_HOST=0.0.0.0:11434`) and connect via your LAN IP.
- **Live model discovery**: queries `{base_url}/api/tags` and falls back to `{base_url}/v1/models`.
- **Zero-copy streaming passthrough**: forwards `/v1/chat/completions`, `/v1/responses`, `/v1/messages`, and `/v1/embeddings` directly via `BodyHandle`.
- **Declarative UI (`zenpie-decl 1.1`)**: exposes `config_schema`, live `StatusView` (with loopback/URL validation notices), and a `test_connection` action.

## Permissions

- `http_allow_hosts`: `ollama.com` (plus user-granted LAN/custom hosts via `allow_hosts`)
- `allow_private_network`: `true` (RFC1918 / IPv6 ULA; loopback remains blocked by host SSRF policy)
- `storage`: `false`
- `call_timeout_ms`: `600000`
