# usage.scanDrivers goldens

Node's real OpenCode and Kilo Code scan readers (`openCodeUsageReader.scan` in
`packages/provider-opencode/src/server/usage.ts`, `kiloUsageReader.scan` in
`packages/provider-acp-registry/src/server/kiloUsage.ts`) and `readAntigravityUsage`
(`apps/server/src/provider/Drivers/antigravityUsageReader.ts`) on the synthetic SQLite databases
and files of `scenario.json`, written to a fresh temp directory (`<root>` in paths). Fake ids and
models only; no real data is read.

`gen_scenario.py` writes `scenario.json`; it builds Antigravity's protobuf metadata blobs.

| Covered | |
|---|---|
| OpenCode | `message` and `session_message` rows (assistant, compaction, user), forks copied through a boundary, `opencode-go` rate models, free gateway models, `time.created` fallbacks, rows before the window, a table without `time_created`, database order (`opencode.db` first, then `localeCompare`), an unreadable database (`partial`), legacy `storage/message/**/*.json` files (mtime skip, ids already seen, BOM, invalid JSON), `OPENCODE_DATA_DIR` lists, `XDG_DATA_HOME` (absolute or not), missing roots |
| Kilo | `kilo*.db`, free-model costs, `modelID` before `model.id`, a database without `message` (`partial`) |
| Antigravity | generation and step metadata, retries with other models, request ids merged across rows and databases, learned, fallback and ambiguous model ids, trajectory timestamps, a file mtime fallback, a non-conversation database, an undecodable blob, nested directories |

`usage_opencode::tests::scan_readers_match_node` compares each step.

## Recording

```sh
python gen_scenario.py > scenario.json
# cwd: a directory whose node_modules is a checkout's apps/server/node_modules
ORTRES_SRC=file:///<checkout>/ node record.mts scenario.json | grep '^{"step"' > node.ndjson
```

Recorded with Node 24.21 on Windows from `c36f8ba2a`.
