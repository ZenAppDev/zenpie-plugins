# Router Core (`router-core`)

`router-core` is ZenPie's exclusive routing plugin. It uses the `router` slot with `cardinality = "exclusive"` and eager activation, and it runs inside `zenpie`. It picks which configured model provider handles each request, tries the next candidate when one fails, and provides logical model names that can point at several providers or at peer instances. If this plugin is disabled or uninstalled, direct `{provider}/{model}` and `{peer}/{model}` calls keep working. Route groups and aliases stop applying, but the saved rules are kept so they work again after reinstallation.

## How to use

Enable the plugin and write route groups in its settings. Each group has a `name`, a `strategy`, and an ordered `candidates` list. A minimal group looks like this:

```json
{
  "routes": [
    {
      "name": "code-model",
      "strategy": "failover",
      "candidates": [
        {"plugin": "provider-zenmux", "provider": "zenmux-builder", "model": "google/gemini-2.5-pro"},
        {"target": "peer", "peer_id": "corp-gpu", "model": "deepseek-r1-70b"}
      ]
    }
  ]
}
```

The strategies are `failover` (try candidates in order and move on when one fails), `round_robin` (take turns in order), and `random` (rotate the order deterministically from a saved cursor). After repeated consecutive failures, a candidate moves to the end of its group until it succeeds again. That failure threshold is defined in [`src/lib.rs`](src/lib.rs) as `BREAKER_THRESHOLD`.

A group may turn on an optional decision backend (`kind = "systemone"` or `kind = "openai_chat"`) that helps choose a candidate, keeps a session on the same target while it stays healthy, adjusts the decision call timeout from recent latencies, and pauses decision calls after repeated failures. The settings, defaults, and limits for that behavior are defined in [`src/config.rs`](src/config.rs), [`src/breaker.rs`](src/breaker.rs), and [`src/affinity.rs`](src/affinity.rs).

## Model names and protocols

When a request names a model, `router-core` looks it up in this order: route group name, alias, provider-qualified model `{provider_id}/{model_id}`, then `default_route`. The lookup itself is implemented in [`src/routing.rs`](src/routing.rs).

Chat requests can also use a candidate whose protocol differs from the request protocol when the route supplies `translatable_protocols`. Non-chat passthrough protocols only match candidates speaking the same protocol. They are never chosen through `default_route`, never used as a cross-protocol fallback for chat requests, and they skip the decision backend. The protocol groups and their accepted spellings are defined in [`src/lib.rs`](src/lib.rs) as `CHAT_PROTOCOLS`, `PASSTHROUGH_PROTOCOLS`, and `normalize_protocol`.

A local candidate with no `protocol` or `protocols` field is treated as `openai_chat`. A peer candidate matches every protocol unless it sets `protocol` or `protocols`, because the peer host routes by protocol itself.

## Limitations

- Peer candidates are forwarded to the peer host once. The peer host receives `X-Zenpie-Hops-Remaining: 0` and does not forward the request onward.
- `allow_cross_zone_fallback` defaults to `false`. It can be set on the group or on a single candidate, and the candidate value wins. `router-core` only passes the switch through. When it is off, `zenpie` blocks a silent fallback from a `local` or `intranet` node to an `external` node.
- The decision backend needs its own model and network access. The plugin manifest allows no hosts, so each decision domain still needs explicit runtime authorization from the host. Static route groups without a decision backend work without it.
