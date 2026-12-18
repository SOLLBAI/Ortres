# usage.claudeSummary goldens

Node's real `UsageService.readSummary` (`apps/server/src/usage/UsageService.ts`), on a cold
service (fresh state dir, no scan cache), over the synthetic Claude Code transcripts of
`scenario.json` (fake ids only). HOME and every other provider's home point into the temp
directory, which holds no data for them, so they only add `missing` sources. Secrets come from a
stub store and Cursor accounts from a stub reader, so nothing real is read.

Each step is one request on its own fresh service:

| Step | What it covers |
|---|---|
| `utc-days` | day buckets; a partial copy then the complete copy of one message (`dedupeWithinFile`); the same message again in a second file (aggregator dedupe); a 1-hour cache write; `speed: "fast"` with a fast multiplier; a record before the window; `<synthetic>`; a price override; `costUSD`; a model alias; an unterminated last line |
| `tokyo-days` | `Asia/Tokyo` days, and `local-llama` as a local model |
| `hourly` | `resolution: "hour"` |
| `filtered` | a `modelFilter` exclude, echoed back |
| `no-rates` | no `usage-model-rates.json`: pricing `unavailable` |
| `empty-window` | a window with no record: a keyed copy outside the window still makes its file scanned |

Written relative to the temp root (`<root>`, `/` separators); a directory's `dev:ino` volume id
is `<volume>`, `readAt` and `scanDurationMs` are placeholders. `usage_service::tests::
claude_summary_matches_node` builds the Claude sources, buckets and pricing in Rust and compares
the whole summary, keeping Node's non-Claude sources.

## Recording

From a directory whose `node_modules` is a checkout's `apps/server/node_modules` (a junction):

```sh
ORTRES_SRC=file:///<checkout>/apps/server/src/ node record.mts scenario.json \
  | grep '^{"step"' > node.ndjson
```

Recorded with Node 24.21 on Windows from `c36f8ba2a`.
