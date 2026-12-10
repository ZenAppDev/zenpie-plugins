# Budget & Spend Ledger (`observer-budget`)

Official pure-Wasm ZenPie `observer` plugin for tracking local per-model and per-agent token usage and estimated spend inside isolated plugin storage (`storage = true`), with configurable daily/monthly budget alerts.

## Capabilities

- **Zero hot-path impact**: runs on ZenPie's async bounded observer bus (`request.completed`, `request.failed`, `mcp.tool_called`).
- **Local-first ledger**: aggregates daily, monthly, per-model, and per-agent requests, input/output tokens, and estimated USD spend in `storage` with bounded retention (default 30 days).
- **Budget threshold alerts**: warns when daily or monthly spend crosses `warn_ratio` (default 80%) or exceeds 100%, with optional HTTPS webhook notification (`FieldKind::AllowHosts` + optional encrypted `observer-budget-webhook` KeyPool token).
- **Declarative UI (`zenpie-decl 1.1`)**: typed `ConfigSchema`, live `StatusView`, and actions (`test_alert`, `export_ledger`, `reset_ledger`).

## Installation

Install from **Plugin Marketplace** in ZenPie Desktop or via CLI:

```bash
zenpie plugins install observer-budget
```
