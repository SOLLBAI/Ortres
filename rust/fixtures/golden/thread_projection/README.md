# Thread projection goldens

Recorded from Node for `rust/crates/ortres-store/src/thread_projection.rs` (O49d, #3098).

- `schema.sql`: the tables and indexes of every `orchestration_v2_projection_*` table, from a
  database built by the real migrations (`SqlitePersistence.layerMemory`). Triggers and virtual
  tables are left out: the rows already hold their effects.
- `world.sql`: every row after the world was written through `ProjectionStoreV2.apply`, with the
  records built from the `<kind>_min` cases of the O49a-c goldens (`turn_item_payload`,
  `projection_run_payloads`, `projection_provider_payloads`).
- `<case>.json`: `ProjectionStoreV2.getThreadProjection(threadId)` encoded with
  `Schema.encodeSync(Schema.toCodecJson(OrchestrationV2ThreadProjection))`, or
  `{ "error": <tag>, "threadId": <id> }` when the read fails:
  - `plain`: three runs, every turn item kind, one or more rows of every other record, a hidden
    interrupt result on a superseded attempt and a shown one, ordinal ties;
  - `side_chat`: a side chat forked from a run, which shows only its own rows;
  - `rolled_back`: a rolled-back run, a held queued turn and cancelled turns;
  - `pending_requests`: a pending approval and a secret request in a waiting run;
  - `node_fork`, `provider_thread_fork`: forks that are not run forks;
  - `rejected_item`: a stored item Node's decode rejects (`ProjectionStoreReadError`);
  - `missing_thread`: no thread row (`ProjectionStoreThreadNotFoundError`).

`generate.mts` writes all of them under a fixed clock; its header says how to run it.
