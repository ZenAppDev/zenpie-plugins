# Budget & Spend Ledger (`observer-budget`)

`observer-budget` is a ZenPie `observer` slot plugin with `cardinality = "multi"` and lazy activation. It runs inside `zenpie` and listens to completed and failed requests. It keeps a local ledger of tokens and estimated cost per model and per AI tool, and warns you when spending approaches the daily or monthly budget you set.

## How to use

Set a daily budget, a monthly budget, or both, in USD. `0` means no limit for that period. You can also set per-model token prices, overriding the default input and output rates, and choose how many days of history to keep. The available settings and their ranges are defined in [`src/lib.rs`](src/lib.rs) and in the settings page the plugin itself renders.

When daily or monthly spend crosses the warning ratio (80% by default), the plugin records a warning. Spending past the budget itself is reported as over budget. If you set a webhook URL, the plugin sends the alert to that HTTPS address as well. The webhook may use an encrypted KeyPool entry named `observer-budget-webhook` for its auth token. The webhook's hostname is authorized at runtime through the settings field, so nothing leaves this machine unless you configure a webhook.

## Limitations

- Costs are estimates. They come from the token rates you configure, not from billing data returned by providers, so treat the ledger as a guide for spotting trends rather than an invoice.
- History is kept only for the retention period you set. Older buckets are dropped when new days arrive, and the ledger lives in this plugin's isolated storage on this machine.
- Listening to requests adds no work to the request path itself. Events arrive asynchronously, so a warning can appear slightly after the request that crossed the threshold.

The action names for testing an alert, exporting the ledger, and resetting it are defined in [`src/lib.rs`](src/lib.rs).
