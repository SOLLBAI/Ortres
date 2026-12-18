# Thread projection goldens

Recorded from Node for `rust/crates/ortres-store/src/thread_projection.rs` (O49d, #3098) and
`rust/crates/ortres-store/src/thread_projection_fork.rs` (O49e, #3099).

- `schema.sql`: the tables and indexes of every `orchestration_v2_projection_*` table, from a
  database built by the real migrations (`SqlitePersistence.layerMemory`). Triggers and virtual
  tables are left out: the rows already hold their effects.
- `world.sql` (threads that are not run forks) and `forks.sql` (run forks and their sources):
  every row after the world was written through `ProjectionStoreV2.apply`, with the records built from the `<kind>_min` cases of the O49a-c goldens (`turn_item_payload`,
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
  - `missing_thread`: no thread row (`ProjectionStoreThreadNotFoundError`);
  - `run_fork`: a fork of a v1 import through a run, inheriting runless rows, a fork item of the
    source's own (twice, as Node does), runs rolled back after the fork, a rolled-back run with a
    cancelled attempt that hides its undelivered input, and not the runs after the fork run;
  - `run_fork_two_levels`: a fork of that fork;
  - `fork_run_rolled_back_before_fork`, `fork_run_rolled_back_after_fork`: the fork run itself
    was rolled back before or after the fork was made;
  - `fork_of_deleted_source`, `fork_run_missing` (the source has no such run),
    `fork_source_missing` and `fork_source_rejected` (the source's read fails with its own id);
  - `fork_cycle_c1`, `fork_cycle_c2`, `fork_of_itself`: the `seenThreadIds` guard.

`generate.mts` writes all of them under a fixed clock; its header says how to run it.
