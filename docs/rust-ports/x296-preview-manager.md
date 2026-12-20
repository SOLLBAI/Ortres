# X296 (#2043): PreviewManager

Source: `apps/server/src/preview/Manager.ts` lines 1-513.
Target: `rust/crates/ortresd/src/preview/manager/mod.rs`; expose it from
`rust/crates/ortresd/src/main.rs` in the existing `mod preview { ... }` block.

## Dependency check

- `#1971` (X838, `packages/shared/src/preview.ts`) is closed and merged via PR #3255.
  `rust/crates/ortres-shared/src/preview.rs` provides:
  - `normalize_preview_url(&str) -> Result<String, PreviewUrlNormalizationError>`
  - `is_preview_url_normalization_error(&PreviewUrlNormalizationError)`
  - `new_preview_tab_id() -> String`
- `FILL_PREVIEW_VIEWPORT` and preview contracts are generated/schema-backed under
  `rust/crates/ortres-types` (`rust/schema/rpc/preview.*.json`), though the crate
  exposes per-RPC DTOs rather than one shared snapshot struct. See Questions.

## Module shape and types

One module is enough for this file: there is no second parallel part for lines 1-513.
Use explicit structs rather than a framework service, mirroring
`preview/session_control.rs`:

- `PreviewSessionState { thread_id: String, tab_id: String, snapshot: PreviewSessionSnapshot }`
- `ManagerState { sessions: Vec<(String, PreviewSessionState)> or IndexMap<String, PreviewSessionState>, revision: u64 }`
  - key is exactly `format!("{thread_id}\u{0000}{tab_id}")` (`compositeKey`, line 92).
  - preserve insertion order/iteration where observable (`sessionsForThread` iterates
    map insertion order in TS).
- `initial_state()` -> empty sessions, revision `0`.
- `PreviewSessionSnapshot` needs all optional fields from the contract:
  `thread_id`, `tab_id`, `nav_status`, `can_go_back`, `can_go_forward`, `viewport`,
  `color_scheme`, `zoom_factor`, `profile_id`, `runtime`, `headless`,
  `automation_owner`, `reveal`, `reveal_request`, `updated_at`.
  JSON names must stay camelCase; `updated_at` is an ISO string from `iso::format`
  so it matches `DateTime.formatIso` (`...sssZ`, milliseconds).
- `PreviewEventDraft` = event without `revision` and `serverEpoch`; commit adds both.
- Error mapping in `normalizeUrl` (lines 105-124):
  - normalization error -> `PreviewInvalidUrlError { inputLength: error.input_length,
    reason: error.reason, protocol: error.protocol, cause }`
  - any other cause -> `{ inputLength: raw_url.length (UTF-16 length), reason: "unexpected", cause }`.

## State, locks, and events

TS uses `SynchronizedRef.modifyEffect` and publishes inside the lock so event order
matches state transitions. Rust equivalent:

- `state: Arc<tokio::sync::Mutex<ManagerState>>`.
- `events: EventBus` implemented with a `Mutex<HashMap<u64, UnboundedSender<PreviewEvent>>>`:
  one unbounded channel per subscriber, publish clones to each sender synchronously
  while the state lock is held. This preserves the unbounded `PubSub` semantics and
  ordering without a lossy broadcast. `events()` returns a stream over a new receiver;
  `subscribe_events()` returns the receiver for callers that subscribe synchronously
  before publishing (tests rely on this).
- `before_close: Arc<Mutex<Vec<BeforeCloseHandler>>>`; `register_before_close` adds a
  handler and returns a drop guard that removes it (the TS `acquireRelease` scope).
  Handler signature: `Fn(Vec<PreviewSessionSnapshot>) -> Pin<Box<dyn Future<Output=()> + Send>>`.
  Call handlers outside the state lock, as TS does in `close`.
- `server_epoch = Uuid::new_v4().to_string()` created once in `make`.
- `random.uuid_v4()` is also used for `revealRequest.id` on each `requestReveal`.
- `current_iso_timestamp()`: `iso::format(now_ms)`; inject a clock function/trait for
  deterministic tests if needed, otherwise reuse `std::time::SystemTime` / `jiff`.

`mutate_existing_session` must implement the TS flow exactly:

1. lock state; look up by composite key; missing -> `PreviewSessionLookupError { threadId, tabId }`
   and no state change.
2. run mutator to get `{ next, emit, result }`.
3. if `emit` is present, increment `revision`, publish event with `revision` and
   `serverEpoch` **before** swapping the session map entry (inside same lock);
   if no emit, keep revision unchanged.
4. replace session; return `result`.

## Method semantics / exact fields

- `open` (191-240):
  - `tabId = new_preview_tab_id()` and for `runtime == "server"` append
    `format!("_{server_epoch}")`.
  - `navStatus`: if `url` present -> `Loading { url: normalized, title: "" }`, otherwise `Idle`.
  - defaults: `canGoBack=false`, `canGoForward=false`,
    `viewport = input.viewport.unwrap_or(FILL_PREVIEW_VIEWPORT)`.
  - only include optional fields when defined; `automationOwner` only when
    `runtime == "server"` and present.
  - inside lock: bump revision, insert snapshot, call `beforePublish(snapshot)` before
    publishing `opened { threadId, tabId, createdAt: updatedAt, serverEpoch, revision, snapshot }`.
- `reportStatus` (242-289):
  - reject if `snapshot.runtime == "server"` and `!input.serverControlled` with
    `PreviewControlRequiredError { tabId }`. This check happens inside the mutation,
    so a rejected report changes neither state nor revision and emits nothing.
  - replace `navStatus`, `canGoBack`, `canGoForward`; preserve viewport fallback
    `FILL_PREVIEW_VIEWPORT`; refresh `updatedAt`.
  - `LoadFailed` emits `failed { threadId, tabId, createdAt, url, title, code, description, download? }`;
    all other statuses emit `navigated { threadId, tabId, createdAt, snapshot }`.
- `markHeadless` (291-317): if already `headless` return unchanged with no event and no
  revision bump; otherwise set `headless = true`, refresh `updatedAt`, emit `resized`.
- `announce` (319-339): do not change snapshot fields; emit `resized` with
  `createdAt = now` and existing snapshot; revision bumps.
- `resize` (341-367): set `viewport`, refresh `updatedAt`, emit `resized`, return snapshot.
- `adjust` (369-406):
  - update optional `colorScheme` and `zoomFactor` only when provided; refresh `updatedAt`.
  - when `hardReload || clear`, event includes `request` with only the provided
    `hardReload: true` and `clear` fields; otherwise no `request` key.
  - always emits `resized` and returns snapshot.
- `requestReveal` (466-495): set `reveal = true`, `revealRequest = { id: new uuid v4,
  force }`, refresh `updatedAt`; emit `navigated` with the new snapshot.
- `close` (408-450):
  - read current state; if `tabId` given select only that session, else all for thread.
  - capture snapshots, release lock, run every `beforeClose` handler with all target
    snapshots (handlers run before closed events; tabs opened meanwhile survive).
  - one timestamp for the batch; under lock delete each target that still exists,
    increment revision once per deleted tab, publish a `closed { threadId, tabId,
    createdAt, serverEpoch, revision }` per tab. If no events, leave state untouched
    (no revision bump).
- `list` (452-464): snapshots for thread sorted by `updatedAt.localeCompare` ascending;
  return `{ sessions, serverEpoch, revision }`. ISO strings compare identically in
  ASCII order; use `icu_collator` only if byte-exact JS localeCompare is needed.
- `events` stream and `subscribeEvents`: see event bus above.

## Tests to port (`Manager.test.ts`, 9 cases)

Every `it.effect` is a test case; use a fresh manager or unique thread ids so shared
state cannot leak:

1. opens a session and emits `opened` with normalized URL (`localhost:5173` ->
   `http://localhost:5173/`; tabId starts `tab_`; one event).
2. keeps profile across status reports.
3. opens a server tab with requested zoom `0.8` and appearance `dark`.
4. reissues presentation requests without replaying them on navigation.
5. orders list snapshots and events with one monotonic revision; same serverEpoch.
6. resizes a tab and preserves viewport across navigation reports; event sequence
   `opened, resized, navigated`.
7. rejects client status reports for server tabs without changing state or events
   (`PreviewControlRequiredError`); serverControlled succeeds.
8. batch close gives each tab its own monotonic revision (`closed` events, list empty).
9. close with explicit tabId removes only that tab.

## Questions / risks

- Generated `ortres_types::preview` has per-RPC DTOs (`PreviewOpenSuccess`,
  `PreviewListSuccessSessionsItem`, ...), not a single `PreviewSessionSnapshot` or
  `PreviewEvent`. Decide whether to use one generated shape as the domain type or add
  a small contract-derived snapshot/event enum in the module; do not duplicate JSON
  field names loosely.
- `beforePublish` and `beforeClose` are closures used by callers; keep them `Send + Sync`
  and document that they must not call back into manager methods while the lock is held.
- Follow repo lint: no `unwrap`/`expect`/`panic` outside `#[cfg(test)]`; use the
  module-level `#![allow(dead_code)]` only like neighbouring port modules.
