# SQLite fixtures

Load this reference only when inspecting or seeding local T3 state directly.

## Select the correct database

When `--base-dir` or `--home-dir` is explicit, runtime state lives under `<base-dir>/userdata` and the database path is `<base-dir>/userdata/statev2.sqlite`. The `<base-dir>/dev` state directory is only the fallback for an implicit development home, preventing an ordinary `vp run dev` from touching production state.

The server copies the V1 `state.sqlite` into `statev2.sqlite` only when `statev2.sqlite` is missing. After the first start, edits to `state.sqlite` change nothing.

Start the target runtime once before seeding so all migrations have run. Use an isolated base directory. Stop the server before writes to avoid racing application state or an active projection.

## Use `sqlite3`

List tables:

```bash
sqlite3 -readonly <base-dir>/userdata/statev2.sqlite ".tables"
```

Inspect current columns before writing a fixture:

```bash
sqlite3 -readonly <base-dir>/userdata/statev2.sqlite "PRAGMA table_info(orchestration_v2_projection_threads)"
```

Back up the database, then apply a SQL fixture from a file that wraps its statements in `BEGIN;`
and `COMMIT;`:

```bash
sqlite3 <base-dir>/userdata/statev2.sqlite ".backup '<base-dir>/userdata/statev2.before-seed.sqlite'"
sqlite3 -bail <base-dir>/userdata/statev2.sqlite < /tmp/t3-seed.sql
```

## Seed projection data carefully

Clients read projects from `projection_projects` and everything else from the `orchestration_v2_projection_*` tables: threads, runs, messages, turn items, runtime requests, plans, and provider sessions. The older `projection_thread*` tables hold V1 history, which the server imports once per thread at startup; later edits there do not reach the UI.

Most V2 rows carry a `payload_json` that must decode against the schemas in `packages/contracts/src/orchestrationV2.ts`. The safest start is a row the app wrote itself: create a thread through the UI, copy its rows, and edit them. Keep identifiers unique, timestamps as ISO strings, and related project, thread, and run IDs consistent.

Direct projection writes are appropriate for ephemeral visual states, edge-case counts, long titles, long timelines, and similar UI fixtures. They do not create a coherent event history. Leave the event log (`orchestration_events`) unchanged, and do not use direct projection writes to claim backend business behavior works.

Use the app's commands or APIs for behavior tests. Use `"${ORTRES_ORTRESD_PATH:-rust/target/debug/ortresd}" --without-node auth ...` for auth state rather than editing `auth_pairing_links` or `auth_sessions`.
