# Thread projection goldens

Recorded from Node for `rust/crates/ortres-store/src/thread_projection.rs` (O49d, #3098),
`rust/crates/ortres-store/src/thread_projection_fork.rs` (O49e, #3099) and
`rust/crates/ortres-store/src/thread_projection_window.rs` (O49f, #3100) and
`rust/crates/ortres-store/src/thread_history_page.rs` (O49h, #3102).

- `schema.sql`: the tables and indexes of every `orchestration_v2_projection_*` table and of
  `orchestration_events` (where a snapshot reads its sequence), from a
  database built by the real migrations (`SqlitePersistence.layerMemory`). Triggers and virtual
  tables are left out: the rows already hold their effects.
- `world.sql` (threads that are not run forks), `forks.sql` (run forks and their sources) and
  `work.sql` (long runs of work):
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

- `window_<case>.json`: `ProjectionStoreV2.getThreadSnapshotWindow(threadId, options)` as
  `{ schemaVersion, snapshotSequence, projection }`, the projection encoded as above, or the
  error. `window_<case>_rows_1`, `_rows_5` and `_rows_snapshot` use `rowLimit` 1, 5 and
  `THREAD_HISTORY_SNAPSHOT_ROW_LIMIT`; `window_<case>_turns` adds `userTurnLimit:
  THREAD_HISTORY_PAGE_POLICY.maxUserTurns` and `deferWork: true`, like the WebSocket snapshot.
  They cover `plain`, `run_fork` and `run_fork_two_levels`; `work` (three folded work groups,
  a group a failed error keeps unfolded, and a running run); `inline` (a folded group of dynamic
  tools with the ones whose output stays inline kept); `turns` (more user turns than a window
  keeps); anchors in the thread, its source and its source's source; a fork whose own user
  turns fill the page, so the source is only counted; a fork with no user turn; pending request
  cards; and missing, deleted and rejected threads and sources.

- `history.sql` and `history_<case>.json`: a fourth world of long threads, and
  `ProjectionStoreV2.getThreadHistoryPage(threadId, cursor, throughEntryId, conversationOnly,
  workMode)` as `{ threadId, throughEntryId?, conversationOnly?, workMode?, pages }`, where each
  page is `{ cursor, page }` and the page is `{ snapshotSequence, items, nextCursor,
  hasMoreHistory, subagents? }` with the rows and subagents encoded on their own (the response's
  ID table is a wire concern), or the error. Walks start from a cursor past the newest row and
  follow `nextCursor` to the start: `chat` (45 user turns with work rows, a failed command with
  output, a wake turn, a subagent, a handoff, a failed edit and a checkpoint), `agent` (170 rows
  and no user turn, its interrupt request and result on different pages), `fork` and
  `fork_two_levels` (run forks one and two levels deep), each with `conversationOnly` off and
  on, and `chat_websocket` (`conversationOnly` with `workMode: "deferred"`). `chat_through_*`
  jump forward from the start to target entries (message ids, item ids, and an item id that is
  not an entry id), with `conversationOnly` off and on; `fork_two_levels_through_source` targets
  a row two levels up. `work_*` fold deferred work, and `work_group_<n>` walks each folded group
  with `workMode: "work"` from its own cursor. `missing_thread`, `deleted_thread`,
  `invalid_cursor` and `work_without_anchor_row` are Node's errors.

`generate.mts` writes all of them under a fixed clock; its header says how to run it.
