# usage.codexResume goldens

Node's real `readTranscriptRecords(…, codexUsageFormat, resumeFrom)`
(`apps/server/src/usage/usageTranscriptReader.ts`, `apps/server/src/provider/Drivers/codexUsage.ts`)
on the `-tail` rollouts of `../usage.codexTranscript/scenario.json` (fake ids only). Each rollout is
cut at every line end and halfway through its middle line; the first part is read cold (its saved
`position`, encoded `CodexScanState` included, is recorded as `first`), then the whole file is read
resuming from that position. At the mid-line cut the variants also run: `rewritten` (the first
byte changed, so the guard fails), `null-state`, `bad-state` (a speed the schema rejects) and
`extra-key` (an unknown key the schema drops).

## Recording

```sh
# cwd: a directory whose node_modules is a checkout's apps/server/node_modules
ORTRES_SRC=file:///path/to/checkout/apps/server/src/ node record.mts ../usage.codexTranscript/scenario.json > node.ndjson
```
