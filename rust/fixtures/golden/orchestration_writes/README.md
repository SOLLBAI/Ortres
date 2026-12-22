# Orchestration write goldens

Recorded from Node's `EventSink` and `EffectOutbox` for the test
`rust/crates/ortresd/src/orchestration_writes.rs`, which replays them through the Rust write layer.

- `schema.json`: the schema and rows Node's migrations leave in a new database.
- `operations.jsonl`: shared sample payloads (`base` lines), then each scenario's operations with
  their result and the rows they changed. A cell is `quote(column)`, or its SHA-256 past 80
  characters.

`record.mts` writes both files; its header says how to run it. Format them with `vp fmt` after. `samples.mts` builds the payloads
from the contracts, so a new event type or field is covered by recording again. Record again after
every migration that changes these tables, too.

The clock is fixed, so no column is masked. The two times the migrations themselves fill in,
`effect_sql_migrations.created_at` and the first `orchestration_v2_projection_metadata.updated_at`,
are set to a fixed time before recording starts. Two tables are left out,
`orchestration_v2_message_search_data` and `orchestration_v2_message_search_idx`: they hold index
pages whose layout depends on the SQLite version. `message_search_index` is compared instead: the
terms each message is indexed under.
