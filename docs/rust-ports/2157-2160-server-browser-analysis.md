# X311–X314: `ServerBrowserPage.ts` lines 302–1436 — Rust port analysis

Snapshot: `origin/main` at `60bb93274` (2026-12-19). Issues: #2157 (X311), #2158 (X312), #2159 (X313), #2160 (X314).

**Result: dependencies #2046 and #1827 are merged, but the four issues are still blocked from a faithful full Rust port.** Missing Rust abstractions/types are not listed in their `Depends on`:
1. A large Playwright/CDP surface (`CDPSession`, `Frame`, full `Page`/`Locator`) that part 1 (`mod.rs`) did not port.
2. Generated `PreviewAutomation*` and `BrowserRecordingFrameRate` contract types absent from `ortres-types`.
3. JS-specific runtime semantics (lookbehind/Unicode-property regex, `WeakMap` identity, serialized page functions, JS UTF-16 length, timers/Promise race) with no agreed Rust representation.
4. No base64 decoder in `ortresd` for JPEG/PNG size reads (small local helper is possible).

This branch is therefore docs-only (`docs/2157-2160-server-browser-analysis`); no Rust code is drafted until the questions below are answered. Pure helpers in each part can be ported immediately once those boundaries are agreed.

## 1. Dependency verification

| Dependency | Issue | Merged | Commit / PR | Rust location |
| --- | --- | --- | --- | --- |
| X310 lines 1–301 | #2046 | closed Done | PR #3380, commit `1aa2ea0ce` | `rust/crates/ortresd/src/preview/server_browser_page/mod.rs` |
| X315 SessionControl | #1827 | closed Done | PR #3048 | `rust/crates/ortresd/src/preview/session_control.rs` |

`main.rs` already wires preview modules (`#[path = "server_browser_page/mod.rs"] pub mod server_browser_page;`, `#[path = "session_control.rs"] pub mod session_control;`).

### What part 1 (`mod.rs`, 924 lines) actually exposes

- Constants: `MAX_EVALUATION_BYTES = 64_000`, `MAX_VISIBLE_TEXT_LENGTH = 20_000`, `MAX_SCREENSHOT_WIDTH = 1280`, `SCREENSHOT_TIMEOUT_MS = 3_000`, `WAIT_POLL_MS = 100`, `DIAGNOSTIC_BUFFER_LIMIT = 200`, `DEFAULT_TIMEOUT_MS = 15_000`, `TARGET_COUNT_MS = 250`, `MAX_TARGET_CHARS = 200`, `SNAPSHOT_TIMEOUT_MS = 10_000`, `FRAME_ANSWER_MS = 1_000`, `MASKED_VALUE` (`mod.rs:19-24,188-190,389,513-514`).
- Error/ref/helper surface: `ServerBrowserOperationError`, `Error { name, message }`, `Locator` (only `scroll_into_view_if_needed`, `bounding_box`), `Page` (only `page_id`, `locator(selector)`, `on(event, listener)`, `viewport_size`), `ConsoleMessage` (`args_len`, `text`), `is_browser_control_interrupted`, `is_server_browser_operation_error`, `to_operation_error`, `with_actionability_reason`, `next_ref_generation`, `invalidate_refs`, `refs_for`, `target_locator`, `PointerReporter`, `no_pointer`, `scroll_into_view`, `target_point`, `SNAPSHOT_SCRIPT`, without-data/console/tree redaction, `page_changed`, `SnapshotStage = String`, `SnapshotStages { running: IndexMap<...>, timed_out: IndexSet<...> }`, `snapshot_timed_out`.
- `mod.rs` declares **no** `mod` lines for parts yet.

### Missing APIs needed by lines 302–1363

- **Playwright types absent:** no `CDPSession` abstraction (TS calls `cdp.send(method, params)` and reads `frameTree`, `executionContextId`, `result`, `exceptionDetails`, `cssVisualViewport`), no `Frame`, no `Page.frames()/mainFrame()/context()/evaluate()/ariaSnapshot()/mouse/keyboard/url()/locator().elementHandle()`, no `Locator` methods (`click`, `hover`, `fill`, `selectOption`, `dragTo`, `evaluate`, `count`, `setInputFiles`), no `Error`/`ConsoleMessage` richer shapes. These calls are **not** in `Depends on`.
- **Generated contracts absent:** `rg PreviewAutomation rust/crates/ortres-types` finds no `PreviewAutomationSnapshot`, `PreviewAutomationSnapshotMetadata`, `PreviewAutomationSnapshotStage`, `PreviewAutomationConsoleEntry`, `PreviewAutomationNetworkEntry`, `PreviewAutomationClickInput`, `PreviewAutomationTypeInput`, `PreviewAutomationHoverInput`, `PreviewAutomationSelectInput`, `PreviewAutomationDragInput`, `PreviewAutomationEvaluateInput`, `PreviewAutomationUploadInput`, `PreviewAutomationPressInput`, `PreviewAutomationScrollInput`, `PreviewAutomationWaitForInput`, `PreviewAutomationSelectResult`, or `BrowserRecordingFrameRate`. They exist in `packages/contracts/src/previewAutomation.ts` and `packages/contracts/src/preview.ts:218` but have not been generated into `ortres-types` (preview.rs has other preview types, not these). Per issue rules, they must be listed under QUESTIONS rather than copied.
- **JS runtime semantics:** `dottedPattern` uses lookbehind `(?<![\p{L}\p{N}_])` and Unicode property escapes with `u` flag; the `regex` crate does not support lookbehind (would need `fancy-regex`/different design). `maskTree` relies on JS `String.replace(regex, (match, offset) => ...)` with lookbehind matches and offsets. `Frame`/`Page` keys rely on JS `WeakMap` identity; `opened`/`answered` rely on `Promise.race` late promises that resolve `undefined` without cancelling; `typeKeys` counts JS UTF-16 code units (`text.length`, `/[^]{1,64}/gu`), not bytes/chars; `focusTextTarget`/`valueOnlyInput`/inline callbacks are **serialized into the page** and cannot be Rust functions as written.
- **No base64 crate** in `ortresd` (`decode` needed by `pngSize`/`jpegSize`); a private standard decoder can be added in the target file, but it must not invent public names.
- **Line drift:** current `ServerBrowserPage.ts` is 1363 lines, not 1436; range boundaries still match the issue numbers exactly (`frameUnanswered` :302, `shrinkPng` :614, `pageAnswer` :945, `NET_ERROR_CODES` :1253). The tail range for #2160 is therefore 1253–1363, not 1253–1436.

## 2. Per-issue breakdown

### #2157 — X311 lines 302–613 → `frame_unanswered.rs`

Actual top-level declarations in the range (issue's list is incomplete; it omits several):
- `frameUnanswered()` :302 (`PreviewAutomationTimeoutError`, timeoutMs 1000, pendingStages `["frames"]`, exact message).
- `isTimeout(cause)` :309 — `Error.name === "TimeoutError"`; maps to `Error` struct check.
- `VALUE_TOO_LONG` :311 exact string.
- `frameSessions` :314 `WeakMap<Frame, Promise<CDPSession>>` — **blocked** (needs `Frame`/`CDPSession`).
- `answered(promise)` :317 — races with `FRAME_ANSWER_MS` timer; returns `undefined` on rejection/timeout and clears timer; **portable with an agreed future/timeout representation**, but TS late promise can resolve after race without cancellation (Rust dropping a future cancels it; preserve with spawned task/shared result if behavior matters).
- `openReaders(page, cdp)` :326-424 — **blocked** on Page frames/context/evaluate, CDPSession send/session lifecycle, frame session cleanup.
- `dottedPattern(values)` :426-458 — **blocked** on lookbehind/Unicode regex; returns `undefined` for empty values and throws `ServerBrowserOperationError` with `VALUE_TOO_LONG` if regex compile/test fails (JS tests empty and `•` to force one/two-byte compilation). Requires decision on regex engine/algorithm.
- `TREE_LINE` :461 regex and `maskTree(tree, dotted)` :465-477 — `TREE_LINE` can port to `regex` (verify exact `[^\s"':]` etc.); `maskTree` **blocked** on dotted RegExp callback/offset semantics.
- `pngSize(base64)` :481 (PNG IHDR bytes 16/20) and `jpegSize(base64)` :486 (SOF markers, validation, throws `"Invalid JPEG screenshot."`), `scaledSize(size, scale)` :512 (`Math.round`; JS rounding is half-up toward +∞, Rust `f64::round` differs for negatives — sizes/scales are non-negative so same; still note).
- `readPageMetrics(cdp)` :521, `captureViewport(cdp, options)` :553 (screenshot timeout `SCREENSHOT_TIMEOUT_MS` message exact), `captureFinalRecordingFrame(cdp, quality)` :581 — **blocked** on CDP abstraction.
- `SHRINK_PNG` :600-613 — string constant; can be copied byte for byte (used by #2158 `shrinkPng`).

Tests covering this range: `JPEG screenshot dimensions` (`ServerBrowserPage.test.ts:30`) exercises `jpegSize` and 5 invalid frames; snapshot deadline tests (`:93`, `:100`, `:115`, `:132`, `:159`, `:187`) exercise capture/dotted/openReaders-side behavior in later ranges. The issue's declaration list omits `pngSize`, `jpegSize`, `scaledSize`, `TREE_LINE`, `maskTree`, `readPageMetrics`, `captureViewport`, `captureFinalRecordingFrame`, `SHRINK_PNG`; confirm whether all are intended for this part (line range says yes).

### #2158 — X312 lines 614–944 → `shrink_png.rs`

Actual top-level declarations:
- `shrinkPng(cdp, png, scale)` :614 — CDP `Page.getFrameTree` / `createIsolatedWorld` / `Runtime.callFunctionOn`; **blocked** on CDP.
- `SnapshotInput` :636 — fields use missing `PreviewAutomationConsoleEntry`, `PreviewAutomationNetworkEntry`, `PreviewAutomationSnapshot["actionTimeline"]`; **blocked** on generated types.
- `renderingOf(input)` :648 — `readPageMetrics` for `"display"`, viewport fallback `{1280,800}`; **blocked** on CDP/contracts.
- `capture(input, deadline, stages, metadataOnly)` :664-777 — full snapshot pipeline: stage tracking (`track` increments/decrements `SnapshotStages.running`, adds stage to `timedOut` on timeout, deletes on success), metrics deadline check, scale, ref invalidation, `openReaders`, bracketing value reads, parallel page state/screenshot, `ariaSnapshot`, iframe check, redaction/masking/truncation, ref rewriting `[ref=eN]` -> `[ref=t3-<generation>-eN]`, snapshot fields; **blocked** on Page/CDP/contracts + JS regex.
- `snapshotTurns` :778 `WeakMap<Page, number>` — blocked on Page identity/key choice.
- `runSnapshot(input, metadataOnly)` :780 — 10s outer timer, retry on failure before deadline and same turn except `VALUE_TOO_LONG`, maps timeout to `snapshotTimedOut(stages)`; **blocked** on contracts/timers/async semantics.
- `snapshot(input)` :806 / `snapshotMetadata(input)` :809 — return missing `PreviewAutomationSnapshot` / `PreviewAutomationSnapshotMetadata`; **blocked** on generated types.
- `click(page, input, pointer)` :813, `namedTargetTimeout(locator, input, cause)` :835, `clickTarget(page, locator, input, timeout, pointer)` :868 — missing `PreviewAutomationClickInput`, full `Page.mouse`/`Locator.click`/`page.once("dialog")`/`Locator.count`; **blocked** on Playwright + contracts. Exact timeout messages/target truncation at `MAX_TARGET_CHARS` and `TARGET_COUNT_MS` must be preserved.
- `FocusCandidate` :895 type and `focusTextTarget(target)` :908 — function is passed to `locator.evaluate`/`page.evaluate` (serialized into page main world); **cannot port as a Rust function**; would need JS source string and a Page evaluate abstraction, changing declaration mapping (QUESTION).

Issue declaration list stops at `stages`, omitting `snapshot`, `snapshotMetadata`, `click`, `namedTargetTimeout`, `clickTarget`, `FocusCandidate`, `focusTextTarget` even though they fall in lines 614–944. Tests: snapshot deadline diagnostics (`:93-277`), click targeting/timeout/dialog/no-match (`:294-377`), dotted masking/data URL snapshots (`:394-560`), snapshot shrink/XML (`:719-788`) — mostly Playwright/Chromium integration tests and need the Playwright abstraction or rewritten harness; cannot be ported as-is with current Rust types.

### #2159 — X313 lines 945–1252 → `page_answer.rs`

Actual top-level declarations:
- `pageAnswer(answer, timeout)` :945 — races timeout with `PreviewAutomationTimeoutError` message `The page did not answer within ${timeout}ms, so no text was typed.`, detail `{ timeoutMs }`; **portable as async timeout helper** if generic future/error mapping agreed.
- `valueOnlyInput(target)` :964 — serialized into page (`locator.evaluate(valueOnlyInput, ...)`), checks `INPUT` and date/time/range type list; **blocked** on JS serialization/Page evaluate.
- `typeKeys(page, text, timeoutMs, deadline)` :980 — splits on `/([\r\n]+)/u`, pieces of 64 UTF-16 code units (`/[^]{1,64}/gu`), checks deadline each piece with exact partial-typing error message/`{ timeoutMs, reason }`, uses `page.keyboard.insertText` for line breaks and `type` for other text; **blocked** on `Page.keyboard` + UTF-16 length semantics.
- `type(page, input)` :1001 — missing `PreviewAutomationTypeInput`, `locator.fill/evaluate`, `page.evaluate`, `page.keyboard.press`; exact target-not-editable message; **blocked**.
- `hover(page, input, pointer)` :1037 — missing `PreviewAutomationHoverInput`, `Page.mouse.move`, `Locator.hover`; **blocked**.
- `select(page, input)` :1053 — missing `PreviewAutomationSelectInput`/`SelectResult`; evaluates option list, matches value first then trimmed label, `Locator.selectOption`; exception message exact; **blocked**.
- `drag(page, input, pointer)` :1088 — missing `PreviewAutomationDragInput`, `Locator.dragTo`, `PointerReporter` phase `"move"`; immediate rejection observation (`Promise.race`/unhandled rejection behavior), 5 steps, bounding box pointer move; **blocked**.
- `setInputFiles(page, input)` :1110 — `PreviewAutomationUploadInput` missing; `Locator.setInputFiles`; **blocked**.
- `press(page, input)` :1117 — `PreviewAutomationPressInput` missing; keyboard modifiers join `"+"`; **blocked**.
- `scroll(page, input)` :1121 — `PreviewAutomationScrollInput` missing; page evaluate source string or locator evaluate; **blocked**.
- `UNRESPONSIVE_SCRIPT_PROBE_MS = 1_000` :1132 (issue list omits this), `stopUnresponsiveScript(cdp, budgetMs = Infinity)` :1138 — CDP race; **blocked** on CDP.
- `evaluate(cdp, input, timeoutMs)` :1153 — `PreviewAutomationEvaluateInput` missing; CDP `Runtime.evaluate` classic then `replMode` retry only for parser SyntaxError with scriptId and no stackTrace and expression includes `"await"`; timeout terminates execution and exact message; exception description/text; `MAX_EVALUATION_BYTES` check using `JSON.stringify(value ?? null)` byte length and message/detail `{ maximumBytes }`; **blocked** on CDP/contracts/JSON.
- `waitFor(page, input)` :1212 — `PreviewAutomationWaitForInput` missing; checks locator count, page text evaluate (JSON.stringify text), URL includes; timeout message `Waited ${timeoutMs}ms without every condition holding.`; 100ms poll; **blocked**.

Issue declaration list stops at `drag`, omitting `setInputFiles`, `press`, `scroll`, `UNRESPONSIVE_SCRIPT_PROBE_MS`, `stopUnresponsiveScript`, `evaluate`, `waitFor`. Tests: click/type/evaluate/drag/unresponsive/wait cases (`:394-1074`, `:1074-1102`), all needing Playwright/CDP.

### #2160 — X314 lines 1253–1363 → `net_error_codes.rs`

Actual declarations:
- `NET_ERROR_CODES` :1253-1264: exact map (10 entries: `ERR_FAILED -2`, `ERR_TIMED_OUT -7`, `ERR_CONNECTION_CLOSED -100`, `ERR_CONNECTION_RESET -101`, `ERR_CONNECTION_REFUSED -102`, `ERR_NAME_NOT_RESOLVED -105`, `ERR_INTERNET_DISCONNECTED -106`, `ERR_ADDRESS_UNREACHABLE -109`, `ERR_CERT_AUTHORITY_INVALID -202`, `ERR_EMPTY_RESPONSE -324`).
- `parseNetError(errorText)` :1266-1270: `description = /ERR_[A-Z\d_]+/.exec(errorText)?.[0] ?? errorText`, `code = NET_ERROR_CODES[description] ?? -2`. **Portable** with `regex`: note JS `\d` is ASCII `[0-9]`; use `[0-9]` explicitly in Rust (Rust `\d` defaults to Unicode digits). Test cases at `ServerBrowserPage.test.ts:1102`: 3 `it.each` rows (`net::ERR_CONNECTION_REFUSED` -> -102; `page.goto: net::ERR_HTTP2_PROTOCOL_ERROR at https://localhost:5173/` -> -2; `net::ERR_TLS13_DOWNGRADE_DETECTED` -> -2).
- `recordingEncoderScript(frameRate)` :1272-1363: pure template string with interpolated `${frameRate}` and `${PROVIDER_SEND_TURN_MAX_FILE_BYTES}`. Needs `BrowserRecordingFrameRate` (missing generated type; TS union `30 | 60` from `packages/contracts/src/preview.ts:217-219`) and `PROVIDER_SEND_TURN_MAX_FILE_BYTES` = `50 * 1024 * 1024` = `52428800` (`packages/contracts/src/chatAttachment.ts:17`), neither currently exported by `ortres-types`. Copy template byte-for-byte (including `AGENT_CURSOR_PATH`, media types, `0x8000` chunking, comments are inside template string and therefore behavior-visible). All other listed names (`canvas`, `context`, …) are local variables inside the JS template; no Rust declarations should be invented for them. **Ready to draft** once the parameter type and constant source are agreed; no TS test for this function.

## 3. Port checklist / readiness

| Issue | Target file | Ready pure work | Hard blockers |
| --- | --- | --- | --- |
| #2157 | `preview/server_browser_page/frame_unanswered.rs` | `frameUnanswered`, `isTimeout`, `VALUE_TOO_LONG`, `answered` (after future semantics), `pngSize`/`jpegSize`/`scaledSize` (add private base64 decoder), `SHRINK_PNG` string | `CDPSession`/`Frame`/full `Page` for `openReaders`/`readPageMetrics`/`captureViewport`/`captureFinalRecordingFrame`; lookbehind/Unicode regex for `dottedPattern`/`maskTree`; omission of half the range from declaration list |
| #2158 | `preview/server_browser_page/shrink_png.rs` | `shrinkPng` only after CDP; `snapshot` orchestration after types | All `PreviewAutomation*` contract types missing from `ortres-types`; full Page/CDP/WeakMap/timers; `FocusCandidate`/`focusTextTarget` are page-serialized JS; declaration list omits `snapshot`/`click` family |
| #2159 | `preview/server_browser_page/page_answer.rs` | `pageAnswer` timeout helper | All `PreviewAutomation*` input/result types missing; Page keyboard/mouse/locator actions; CDP evaluate/terminate; JS-serialized functions; UTF-16 length semantics; declaration list omits `setInputFiles`/`press`/`scroll`/`stopUnresponsiveScript`/`evaluate`/`waitFor` |
| #2160 | `preview/server_browser_page/net_error_codes.rs` | `NET_ERROR_CODES`, `parseNetError` (regex ASCII `\d`), recording script string | `BrowserRecordingFrameRate` and `PROVIDER_SEND_TURN_MAX_FILE_BYTES` not in generated Rust contracts; line range ends 1363 not 1436 |

Wiring when implemented: part 1 `mod.rs` has no `mod` lines; add `pub mod frame_unanswered;`, `pub mod shrink_png;`, `pub mod page_answer;`, `pub mod net_error_codes;` there (or agree the issue-file rule allows that `mod` line in `mod.rs`, not `main.rs`). Top-level `main.rs` already includes the module.

## 4. Questions to settle before coding

1. Should `ortres-types` be regenerated to include `PreviewAutomation*` and `BrowserRecordingFrameRate` (schema/typegen change), or should these ports wait for a separate contracts-generation issue? Per rules, do not copy them locally.
2. How should Playwright/CDP be represented in Rust? Part 1 defined only minimal `Locator`/`Page`/`ConsoleMessage`; parts 2–4 need `CDPSession::send`, `Frame`, `Page.context/frames/mainFrame/evaluate/ariaSnapshot/mouse/keyboard/url`, `Locator` actions, live child/promise semantics. Is that a new shared abstraction issue, or are these four issues blocked until the runtime that will host them exists?
3. Regex lookbehind/Unicode properties (`dottedPattern`) and JS `RegExp` size/test behavior: add `fancy-regex` (Cargo.toml outside allowed files), implement masking without lookbehind, or keep `dottedPattern` out as NOT DONE?
4. Serialized page callbacks (`focusTextTarget`, `valueOnlyInput`, inline evaluate closures) and the script constants: port as Rust `&'static str` JavaScript source (with exact names mapped) or wait for page-evaluation abstraction?
5. `typeKeys` length/char counting uses UTF-16 code units and `typeKeys` partial-typed reason uses `text.length`; confirm exact match requirement (including emoji/non-BMP) and whether `text.chars().count()` is acceptable.
6. Confirm corrected line ranges/declaration lists: current file ends at 1363 (not 1436), and each issue's generated declaration list is missing several top-level declarations in its line range (listed above). Should parts follow line ranges or declaration lists?
7. Is `PROVIDER_SEND_TURN_MAX_FILE_BYTES = 52428800` to be taken from generated contracts (`chatAttachment.ts`) or hardcoded? `recordingEncoderScript` must keep numeric interpolation byte-identical.
8. For #2157's `jpegSize`/`pngSize`, is adding a private base64 decoder in the target file acceptable (no new crate dependency), or should a shared base64 helper issue land first?

Until items 1–2 are resolved, a full faithful port of #2157–#2160 cannot meet the issue self-check ("nothing skipped silently", "tests real", "no placeholders"). The safe next step is docs-only, then split off the shared abstractions/types prerequisite or port only the pure subsets under corrected issues.
