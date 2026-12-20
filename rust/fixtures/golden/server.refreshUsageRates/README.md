# server.refreshUsageRates

Node's real `UsageService.refreshRates`, each case on its own fresh service over the
`usage-model-rates.json` of `scenario.json` (absent where `ratesFile` is null), state
directory otherwise empty:

| Case | What it covers |
|---|---|
| `cached` | a saved table: `cached`, its `fetchedAtMs` formatted, entries plus the bare-name alias Node adds (`knownModels` counts the table) |
| `missing-file` | no rates file: `unavailable` |
| `empty-document` | an empty document: `unavailable`, `fetchedAt` null |
| `incomplete-entries` | an entry without an output rate is dropped; the complete one stays |
| `cached-once` | the file is rewritten under the same service: the second answer is the first load's, as `Effect.cached` keeps it |

`server_refresh_usage_rates::tests::refresh_usage_rates_matches_node` runs the Rust handler
on the same state directories (a fresh `RatesCache` per case, the same cache again after a
rewrite) and compares the whole pricing.

## Recording

From a directory whose `node_modules` is a checkout's `apps/server/node_modules` (a junction):

```sh
ORTRES_SRC=file:///<checkout>/apps/server/src/ node record.mts scenario.json \
  | grep '^{"name"' > node.ndjson
```

Recorded with Node 24.21 on Windows from `77024cb85`.
