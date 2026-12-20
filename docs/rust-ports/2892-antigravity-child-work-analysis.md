# #2892 X412 — AntigravityChildWork.ts lines 304–614 analysis

## Status: BLOCKED (docs only)

The issue asks to port lines 304–614 into
`rust/crates/ortresd/src/provider/acp/antigravity_child_work/complete.rs`, using the shared
types and helpers from part 1 (`mod.rs`, issue #2052). It cannot be implemented as a complete
unit because part 1 does not provide the shared declarations this part needs, and this part
calls a later function that is not in its scope.

### Blockers

1. **#2052 part 1 left required declarations NOT DONE.** `rust/crates/ortresd/src/provider/acp/antigravity_child_work/mod.rs`
   currently defines only constants, launch decoding/description and `proto_fields()`; its own
   module header says:
   `NOT DONE: findInvokeRecord (and its helpers complete, decodeInvokeRecord, plannerInvokeCallIds, messages/message/text)`.
   The shared types/helpers from TS lines 1–303 needed by lines 304–614 are absent:
   - `InvokeRecord` (TS lines 125–132) — needed by `complete`, `readChildTranscript`, `readAntigravityChildWork`.
   - `BatchLaunch` (TS lines 182–185) — needed by `readAntigravityChildWork` input.
   - `NATIVE_ID` (TS line 134) — needed by `readAntigravityChildWork` (and later detached helpers).
   - `findInvokeRecord` (TS lines 203–302) — called by `readAntigravityChildWork`.
   - `decodeInvokeRecord` / `plannerInvokeCallIds` / proto `messages`/`message`/`text` — used by `findInvokeRecord`.
   Per the port rules, part 2 must use what part 1 defines and must not redefine shared types;
   these are missing.
2. **`findDetachedInvokeRecord` is outside this scope and not ported.** `readAntigravityChildWork`
   (TS lines 450–454) calls `findDetachedInvokeRecord` defined at TS lines 615+ (not in lines
   304–614, and not in `mod.rs`). Per the rule for calls to unported code, `readAntigravityChildWork`
   must be left out / marked NOT DONE until the later part file exists.
3. **Tests exercise later parts.** All 13 cases in `AntigravityChildWork.test.ts` call
   `readAntigravityChildWork` end-to-end, including detached 1.5 launches, transcript budgets,
   sibling proof, and inbox steps that require `findDetachedInvokeRecord`, `listDetachedChildIds`,
   and `detachedLaunchCall`.

## Dependency status

| Dependency | State | Evidence |
| --- | --- | --- |
| #2052 X411 `AntigravityChildWork.ts` lines 1–303 | CLOSED / COMPLETED (but partial, see blocker 1) | `rust/crates/ortresd/src/provider/acp/antigravity_child_work/mod.rs` exists; header lists `findInvokeRecord` etc NOT DONE; registered at `main.rs:612-613` |
| #1842 X1053 `AntigravityProfilePaths.ts` | CLOSED / COMPLETED | `rust/crates/ortresd/src/provider/acp/antigravity_profile_paths.rs` provides `antigravity_managed_path` and `antigravity_profile_root` |
| #1251 / #1249 / #1248 `AntigravityProtocol.ts` (imports already available) | CLOSED / COMPLETED | protocol helpers available in the Rust port |
| Manager scope note `#2052 t0` | Part 1 merged but incomplete for part 2 dependencies | see blockers |

## Declarations checklist (lines 304–614)

All declarations below are **NOT DONE (blocked)** — none were ported in this docs-only PR:

- `complete` — needs `InvokeRecord` from part 1 (missing).
- `TranscriptLine`, `decodeTranscriptLine` — schema/JSON decoding; portable once shared types exist, but blocked with the file (no partial file added per issue rule: port only complete source file).
- `decodeArgument`, `toolArguments` — JSON-in-string tool arguments decoding; blocked with file.
- `capText` — `value.length <= limit ? value : value.slice(0, limit) + "\uFFFD"`; blocked with file.
- `transcriptSteps` — line decoding + bound tail, launch prompt envelope skip, `toolCalls` cap; blocked with file.
- `launchPrompt` — local variable in `transcriptSteps` (`prompt.trim()`); blocked with file.
- `readChildTranscript` — needs `antigravityManagedPath` / `antigravityProfileRoot` (available) plus `InvokeRecord` child type (missing); includes file URL conversion, realpath check, O_NOFOLLOW open, tail read and line-boundary handling; blocked with file.
- `expected`, `named`, `handle`, `stat`, `tailStart`, `readStart`, `buffer`, `bytes`, `lineStart`, `newline`, `contents` — locals inside `readChildTranscript`; blocked with file.
- `AntigravityChildWorkReadError` — message `"Could not read Antigravity subagent records."`; blocked with file.
- `readAntigravityChildWork` — needs `findInvokeRecord` (missing part 1) and `findDetachedInvokeRecord` (later scope); blocked.
- `profileRoot`, `record`, `databasePath`, `database`, `byteCap` — locals inside `readAntigravityChildWork`; blocked.
- `decodeChildMessage`, `decodeDetachedSubagent` — schema decoders; blocked with file.
- `readInbox` — needs `MAX_MESSAGE_FILES` (in mod.rs), `MAX_STEP_BYTES` (in mod.rs), error strings `"Too many messages"` and `"Unreadable"`; blocked with file.

## Tests

`apps/server/src/provider/acp/AntigravityChildWork.test.ts`: **13 cases** —
TS cases: 13, Rust cases: 0 (all NOT DONE due to blockers):
1. follows an auto-approved call id through its planner step to the record
2. needs proof that the call id belongs to the parent's record
3. matches a permission-prompt call by its launch text, only when unique
4. leaves an auto-approved batch's record out of a launch-text match
5. reads no transcript outside the child's own profile path
6. reads only the tail of a large transcript
7. refuses links between children and sessions inside the same profile
8. declines a launch-text match it cannot prove unique within its scan bounds
9. keeps the batch view for a batch over the child limit
10. follows a detached 1.5 launch id through the child's inbox to its transcript
11. counts a detached child killed before it reported as no longer at work
12. shares one transcript budget across the batch
13. detects unread high-priority inbox wakes and trailing waking SYSTEM_MESSAGE steps

## What is needed to unblock

1. Fix #2052 part 1 (`mod.rs`) to port the shared `InvokeRecord`, `BatchLaunch`, `NATIVE_ID`,
   `decodeInvokeRecord`, `plannerInvokeCallIds`, `messages`/`message`/`text`, and
   `findInvokeRecord` declarations (TS lines 1–303). `complete` belongs to this part and can then
   be used by `findInvokeRecord`.
2. Port the later part (TS lines 615–822) containing `findDetachedInvokeRecord`,
   `listDetachedChildIds`, `detachedLaunchCall`, `readDetachedSubagent` (or move their definitions
   to a shared part), so `readAntigravityChildWork` can resolve.
3. Then implement `complete.rs` with all lines 304–614 and port the 13 TS test cases.

No Rust files were added or edited; `Refs #2892` (blocked).
