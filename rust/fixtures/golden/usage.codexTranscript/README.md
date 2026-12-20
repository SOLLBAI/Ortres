# usage.codexTranscript goldens

Node's real `parseCodexLine` and `readTranscriptRecords(…, codexUsageFormat)`
(`apps/server/src/provider/Drivers/codexUsage.ts`, `apps/server/src/usage/usageTranscriptReader.ts`)
on the synthetic Codex rollouts of `scenario.json` (fake ids and models only; no real rollout is
read):

1. `lines`: each scenario's lines through one `initialCodexScanState()`, the records per line and
   the state's `malformedRecordTimestamps`. Scenarios cover cumulative and legacy snapshots, the
   model/tier/session carry, `unresolvedServiceTierTurnId`, malformed and zero-component counters,
   restarts and replays, rewinds, `token_usage_record` ledgers (identified and bridged), fork-copy
   suppression, cache writes, odd JSON shapes and a CRLF line.
2. `read`: each scenario written as a file, with a final newline and without one (the unterminated
   tail goes to `tailRecords`, parsed against a copy of the state). Only what `UsageService` reads
   is recorded; the encoded scan state is not.

## Recording

```sh
# cwd: a checkout's apps/server (for its node_modules)
ORTRES_SRC=file:///path/to/checkout/apps/server/src/ node record.mts scenario.json > node.ndjson
```
