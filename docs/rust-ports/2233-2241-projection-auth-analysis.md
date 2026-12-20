# Rust port analysis: #2233 #2237 #2239 #2240 #2241 (projection / auth persistence)

Base: `origin/main` `60bb93274`. Dependency check and status for this heavy persistence batch.

| Issue | Port | TS source | Dependency check | Rust status |
| --- | --- | --- | --- | --- |
| #2233 | X189 | `apps/server/src/orchestration-v2/ProjectionMaintenance.ts` | #2116/#2184/#2185 present; `EVENT_LOG_PRUNE_MARK` / `EVENT_LOG_PRUNED_THROUGH` missing in Rust | **BLOCKED — docs only** |
| #2237 | X277 | `apps/server/src/persistence/AuthPairingLinks.ts` lines 1–452 | #1820 `errors.rs` present; #2116/#2184/#2185 present; contract types `AuthEnvironmentScopes` / `AuthClientMetadata` missing in `ortres-types` | **BLOCKED — docs only** |
| #2239 | X285 | `apps/server/src/persistence/ProviderSessionRuntime.ts` lines 1–442 | #1820 present; contract types `ProviderSessionRuntime` / `AgentSessionImportSource` missing in `ortres-types` | **BLOCKED — docs only** |
| #2240 | X286 | `apps/server/src/persistence/PullRequestFilesViewed.ts` | #1820 present; #2116/#2184/#2185 present; no generated contract types needed (plain scope/mark rows) | **READY — implemented** |
| #2241 | X287 | `apps/server/src/persistence/PullRequestReviewGuides.ts` | #1820 present; #2116/#2184/#2185 present; `PullRequestReviewGuide`/`ThreadPullRequestKey` not in `ortres-types` (ported with JSON `Value` + notes) | **READY (draft) — implemented** |

Verification:

```
cargo fmt --check
cargo clippy -p ortres-store --all-targets -- -D warnings
cargo test -p ortres-store pull_request_files_viewed   # 3 passed
cargo test -p ortres-store pull_request_review_guides  # 3 passed
```

## #2240 X286 PullRequestFilesViewed — implemented

File: `rust/crates/ortres-store/src/pull_request_files_viewed.rs` (registered in
`src/lib.rs`), following the existing `rusqlite::Connection` repository pattern in
`ortres-store` (e.g. `orchestration_command_receipts.rs`).

- `PullRequestFilesViewedScope { provider, host, repository, number: i64, viewer }`,
  `PullRequestFileViewedMark { path, revision: Option<String> }`,
  `PullRequestFileViewedUpdate { path, revision, viewed }`,
  `SetPullRequestFilesViewedInput { scope, files, viewed_at }`,
  `PullRequestFilesViewedPage { files, truncated }`, `MAX_FILES_VIEWED_ROWS = 500`,
  `PullRequestFilesViewedRepository`.
- `list`: exact SELECT with `ORDER BY path LIMIT 501`; returns first 500 and sets
  `truncated = rows.len() > 500`.
- `set`: transaction (`unchecked_transaction`) over files; viewed -> INSERT with
  `ON CONFLICT (provider, host, repository, number, viewer, path) DO UPDATE SET revision
  = excluded.revision, viewed_at = excluded.viewed_at`; not viewed -> exact DELETE.
- Error mapping via `to_sql_or_decode_error(sqlOperation, decodeOperation)` and
  `PersistenceSqlError`/`PersistenceDecodeError` with operation names
  `listPullRequestFilesViewed`, `PullRequestFileViewed`, `setPullRequestFilesViewed`.
- Tests (no TS test file; one per branch): list ordering and revision values including
  empty-string deletion marker vs null; upsert revision + delete unviewed path; limit
  truncation at 501 rows (returns 500, truncated true).

## #2241 X287 PullRequestReviewGuides — implemented (draft with JSON Value)

File: `rust/crates/ortres-store/src/pull_request_review_guides.rs` (registered in
`src/lib.rs`).

- `ThreadPullRequestKey { host, repository, number: i64 }`, `GuideRow { guide: Value }`,
  `PullRequestReviewGuideRepository<'a>` over `&rusqlite::Connection`.
- `get`: SELECT `guide_json` by host/repository/number; missing -> None; parses JSON
  into `Value`; damaged JSON -> `PersistenceDecodeError` operation
  `PullRequestReviewGuide`.
- `put`: serializes guide JSON then INSERT ... ON CONFLICT (host, repository, number) DO
  UPDATE SET guide_json = excluded.guide_json; SQL errors operation
  `getPullRequestReviewGuide` / `putPullRequestReviewGuide`.
- Note: contracts `PullRequestReviewGuide` and `ThreadPullRequestKey` are absent from
  `ortres-types`; this draft stores/returns JSON `Value` instead of inventing copies.
  Replace with generated types when contract typegen adds them.
- Tests (no TS test file): missing guide -> None; put/get + overwrite; damaged stored
  JSON returns decode error containing `Decode error in PullRequestReviewGuide`.

## #2233 X189 ProjectionMaintenance — BLOCKED (docs only)

Dependency check:
- #2116/#2184/#2185 node_sqlite_client Rust files exist. ✅
- Imported `EVENT_LOG_PRUNE_MARK` and `EVENT_LOG_PRUNED_THROUGH` from
  `persistence/OrchestrationEventStore.ts` (#1102) do not exist as Rust constants
  (`rg` finds no `pub const EVENT_LOG_PRUNE_MARK` / `EVENT_LOG_PRUNED_THROUGH` under
  `rust/`; only `ORCHESTRATION_V2_PROJECTION_SCHEMA_VERSION` is present in
  `ortres-store/src/shell_snapshot.rs` and `thread_projection_window.rs`). The
  projection event store SQL client layer is also not ported; implementation is blocked
  outside this issue's allowed file.

Breakdown for the dedicated pass (`rust/crates/ortres-orchestration/src/projection_maintenance.rs`):
- `ProjectionMaintenanceError { operation, cause? }`, `ProjectionMaintenanceV2Shape
  { pruneEventStore(betweenPages?) -> { deletedEventCount, deletedReceiptCount,
  reclaimableBytes } }`, `ProjectionMaintenanceV2`, `MetadataRow`.
- Constants: `RETAINED_EVENT_HISTORY = 1 day`, `PAGE_SIZE = 50`,
  `REFERENCE_SCAN_WINDOW = 1000`.
- `writeMetadata`: upsert projection_name/schema_version/last_sequence/updated_at.
- `readPromptReferences`: paged scan `sequence > cursor AND <= windowEnd` of
  `subagent.updated` / `turn-item.updated` with integer `promptSequence`.
- `pruneEvents`: includes keptHeadReferences for stream heads <= throughSequence; pages
  rows with prunable CASE (not application_event_version=1, not thread.created, not
  running run.updated, not stream newest row); inside transaction re-reads appended rows
  and deletes unreferenced candidates via `IN`; yields between pages; returns count.
- `pruneImportedLegacyHistory`: pages v1 events joined to legacy_imports with non-null
  transcript_imported_at (index `idx_orchestration_events_application_sequence`), deletes
  events; pages command receipts with command_type='legacy' aggregate_kind='thread'
  matching imported thread, deletes command_ids; returns counts.
- `pruneEventStore`: reads metadata (thread-projections, prune mark, pruned through),
  fixed head/receipt rowid bounds, mark due when now - updated_at >= retained day;
  publishes `EVENT_LOG_PRUNED_THROUGH` before deleting events; updates mark when absent
  or due; runs legacy prune; `PRAGMA freelist_count * PRAGMA page_size` reclaimableBytes;
  maps errors to `ProjectionMaintenanceError` operation `"prune event store"`.
- Tests (`ProjectionMaintenance.test.ts`): prunes covered events after retained day
  (thread created + item compaction events, subagent prompt anchors, running run update
  kept, remaining event ids assertion), plus cases for prompt references and legacy
  imported history (port all cases once event store port is available).

## #2237 X277 AuthPairingLinks lines 1–452 — BLOCKED (docs only)

Dependency check:
- #1820 merged: `rust/crates/ortres-store/src/errors.rs` has `PersistenceSqlError`,
  `PersistenceDecodeError`, `PersistenceErrorCorrelation`, error type alias
  `AuthPairingLinkRepositoryError`. ✅
- #2116/#2184/#2185 node_sqlite_client Rust files exist. ✅
- Contract types `AuthEnvironmentScopes` and `AuthClientMetadata` are not in
  `rust/crates/ortres-types` (`rg` count 0). Decoding `AuthPairingLinkRecord` requires
  them; per rules no local copies. Blocked until contract typegen includes them.

Breakdown for `rust/crates/ortres-store/src/auth_pairing_links/mod.rs`:
- Constants `MCP_APPROVAL_SUBJECT_PREFIX = "mcp-approval:"`,
  `PEER_LINK_PAIRING_SUBJECT_PREFIX = "mcp-approval:peer-link:"`; `SqliteFlag` 0|1.
- Types: `AuthPairingLinkRecord` (id, credential, method desktop-bootstrap|one-time-token,
  scopes JSON, subject, label?, proofKeyThumbprint?, createdAt/expiresAt ISO,
  consumedAt?/revokedAt? ISO, requiresConnectApproval 0|1, connectApproved 0|1,
  requestedClient? JSON); create/consume/list/revoke/getByCredential/getActiveById/
  findPendingConnect/revokeUnspentByProofKey/recordConnectRequestClient inputs; raw DB row
  + `decodeAuthPairingLinkDbRow`; `AuthPairingLinkRepository` 9 methods;
  `toPersistenceSqlOrDecodeError` with correlation `{ pairingLinkId }`;
  `make`, `sql`, `createPairingLinkRow`.
- SQL details: create INSERT auth_pairing_links (id, credential, method, scopes JSON,
  subject, label, proof_key_thumbprint, requires_connect_approval, created_at,
  expires_at, consumed_at NULL, revoked_at NULL).
- consumeAvailable UPDATE consumed_at with filters revoked_at NULL, consumed_at NULL,
  expires_at > now, MCP subject only when subject = allowedSubject, proof key match,
  requires_connect_approval verified against auth_connect_devices, requestedScopes
  intersection, requiredScopes containment; RETURNING row with connectApproved EXISTS
  and requested_client_json.
- listActive active + unexpired ordered created_at DESC, id DESC; revoke denies pending
  connect request (connect_denied = requires_connect_approval) and excludes already
  approved requests; getByCredential; getActiveById; findPendingConnect includes denied
  but unconsumed unexpired with requires_connect_approval=1 ordered desc limit 1;
  recordConnectRequestClient sets requested_client_json only when requires approval and
  currently NULL; revokeUnspentByProofKey filters bound key / keep key / includeUnbound;
  operations names and correlation as in TS.
- No TS test file; write branch tests per method (create/consume/list/revoke/credential/
  pending/record client/revoke unspent, decode errors, expiry/approval filters).

## #2239 X285 ProviderSessionRuntime lines 1–442 — BLOCKED (docs only)

Dependency check:
- #1820 `errors.rs` present with `ProviderSessionRuntimeRepositoryError`. ✅
- #2116/#2184/#2185 node_sqlite_client Rust files exist. ✅
- Contract types `ProviderSessionRuntime` and `AgentSessionImportSource` are not in
  `rust/crates/ortres-types` (`rg` count 0). Blocked until contract typegen includes
  them; `RuntimeMode` exists.

Breakdown for `rust/crates/ortres-store/src/provider_session_runtime/mod.rs`:
- `ProviderSessionRuntime` fields: threadId, providerName, providerInstanceId?,
  adapterKey, runtimeMode, status starting|running|stopped|error, lastSeenAt ISO,
  resumeCursor JSON?, runtimePayload JSON?.
- Inputs get/delete by threadId, recordImportedTranscript { threadId, source },
  upsert options onConflict update|ignore; repository methods upsert,
  recordImportedTranscript, getByThreadId, list({excludeStopped?}),
  deleteByThreadId; raw row decode stripping `importedTranscripts` from payload on
  upsert unless JSON object; conflict update preserves existing importedTranscripts via
  json_set/json_extract while inserting payload without importedTranscripts.
- upsertRuntimeRow/insertRuntimeRow SQL with CASE json_remove when payload object;
  recordImportedTranscriptRow CTE updates `$.importedTranscripts` keeping existing array
  entries whose providerInstanceId/filePath differ from source and appending source;
  get SELECT aliases; list optional WHERE status != 'stopped' ordered last_seen_at ASC,
  thread_id ASC; list skips undecodable rows with warning log
  `provider.session.runtime.row-skipped`; delete by thread.
- Error operation names: `upsert:query`/`upsert:encodeRequest` with correlation
  threadId, `recordImportedTranscript:query`/`:encodeRequest`, `getByThreadId:query`/
  `:decodeRow`, `list:query`/`:decodeRows`, `deleteByThreadId:query`.
- No TS test file; write branch tests per method/branch (upsert insert/update preserving
  imported transcripts, ignore conflict, record transcript dedupe/append, get decode
  errors, list excludeStopped/skip bad row, delete).
