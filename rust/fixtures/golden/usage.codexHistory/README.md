# usage.codexHistory goldens

Node's real `CodexUsageHistory.resolve` (`apps/server/src/usage/CodexUsageHistory.ts`) on the
synthetic cases of `scenario.json`, in an in-memory database migrated by Ortres's own migrations
(fake ids only; no real database is read). Each case gets its own thread, run, attempt and Codex
provider turn plus the `run.updated` events its selection or `events` give. The first line holds
the three tables' `CREATE` statements and every row written, which the Rust test replays into the
same tables; the other lines hold each request and the speed Node resolved (`null` for none).

## Recording

```sh
# cwd: a directory whose node_modules is a checkout's apps/server/node_modules
ORTRES_SRC=file:///path/to/checkout/apps/server/src/ node record.mts scenario.json > node.ndjson
```
