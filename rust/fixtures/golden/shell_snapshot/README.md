# Thread shell snapshot goldens

Recorded from Node for `rust/crates/ortres-store/src/shell_snapshot.rs` (#1276).

- `schema.sql`: the tables and indexes of `orchestration_events` and every
  `orchestration_v2_projection_*` table, from a database built by the real migrations
  (`SqlitePersistence.layerMemory`). Triggers are left out: the rows already hold their effects.
- `world.sql` (threads a-h) and `world2.sql` (threads p1-p6, k1-k4): every row after the world was
  written through `ProjectionStoreV2.apply`.
- `<world>_<case>.json`: `ProjectionStoreV2.getShellSnapshot(options)` encoded with
  `Schema.encodeSync(Schema.toCodecJson(OrchestrationV2ThreadShellSnapshot))`, for the cases
  `default`, `active`, `archive`, `project`, `family`, `worktree` and `thread_ids`.
- `<world>_thread_shells.json`: `getThreadShell(id)` for each id, `null` when it has none.

`generate.mts` writes all of them; its header says how to run it.
