# usage.fullSummary goldens

Node's real `UsageService.readSummary` (`apps/server/src/usage/UsageService.ts`), on a cold
service, over synthetic data for every built-in usage driver that reads local files: Claude Code,
Codex, Grok, Pi, Omp, OpenCode, Antigravity and Kilo Code. Muse lists nothing (its binary is not
on `PATH`) and Cursor has no API key. `gen_scenario.py` builds `scenario.json` from the other usage
goldens' synthetic lines and databases (fake ids only).

| Step | What it covers |
|---|---|
| `all-days` | every driver's sources and buckets; one Codex session in two rollouts (`sharedSessions` cross-file keys); Codex malformed records; Pi and Omp reading one directory; Antigravity's instance profile (`missing`) |
| `new-year` | `Asia/Tokyo` days |
| `hourly` | `resolution: "hour"` |
| `malformed-only` | a window holding only malformed Codex records: `skippedFiles` |
| `filtered` | a `modelFilter` include |

The recorder is `usage.claudeSummary`'s with databases added; paths, volume ids, `readAt` and
`scanDurationMs` are written the same way. `usage_service::tests::full_summary_matches_node`
compares whole summaries.

## Recording

```sh
python gen_scenario.py > scenario.json
ORTRES_SRC=file:///<checkout>/apps/server/src/ node record.mts scenario.json \
  | grep '^{"step"' > node.ndjson
```

Recorded with Node 24.21 on Windows from `c36f8ba2a`.
