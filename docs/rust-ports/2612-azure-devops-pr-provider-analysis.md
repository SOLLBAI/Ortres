# X870 `AzureDevOpsPullRequestProvider.ts` lines 453–773 — Rust port analysis

Snapshot: `origin/main` at `8d5019038` (2026-12-19). Issue: #2612. Target: `rust/crates/ortresd/src/forge/source_control_azure_devops/server_azure_dev_ops_pull_request_provider/head_sha.rs`.

**Result: BLOCKED by open `Depends on` issues and absent Azure provider part 1/diff/CLI modules.** This branch is docs-only (`feat/2612-azure-devops-pr-provider-part2`); no Rust code is drafted. Selected as a free unclaimed issue after #2118 was already implemented in open PR #3416 (branch `feat/2117-2122-bounded-remote-theme`).

## Dependency status

Issue `Depends on`:
- #2441 X867 `AzureDevOpsPullRequestCli.ts` 1–315 — **Open / Backlog** (no linked PR)
- #2522 X868 `AzureDevOpsPullRequestCli.ts` 316–879 — **Open / Backlog**
- #2580 X869 `AzureDevOpsPullRequestProvider.ts` 1–452 (part 1) — **Open / Backlog**
- #1983 X875 `azureDevOpsDiff.ts` — **Open / Backlog**
- #2194 X881 `src/shared/definition.ts` — **Open / Backlog**
- #2128 X898 `PullRequestProvider.ts` 306–710 — **Open / Backlog**
- #1990 X897 `PullRequestProvider.ts` 1–305 — **Closed Done**, PR #3350 merged (`server_pull_request_provider/mod.rs`)
- #1998 X907 `pullRequestChecks.ts` — **Closed Done**, PR #3351 merged (`server_pull_request_checks.rs`)

Per rule 1, #2612 stops here. The target folder `server_azure_dev_ops_pull_request_provider/` does not exist on main (only `server_azure_cli_launcher.rs`, `server_azure_dev_ops_blob_zip.rs`, `server_azure_dev_ops_change_request_template.rs`, `server_azure_dev_ops_diff.rs`, `shared_icon.rs`); part 1 `mod.rs` must exist first.

## Additional missing inputs

- **Part 1 shared types/helpers absent:** `AzureDevOpsPullRequestProvider.ts` 1–452 defines `locationOf`, `readChecks`, `toChangeRequest`, `toSummary`, `fail`, `unsupported`, `readTexts`, `readBlobs`, `diffScope`, `changesOf`, `listLatestChanges`, `listIterations` usage, caches (`LOCATION_CACHE_CAPACITY = 128`, `CHANGES_CACHE_CAPACITY = 32`, `MAX_DIFF_SPAWNS = 8`, `DIFF_FILE_CONCURRENCY = 4`, `BLOB_BATCH_FILES = 100`), `EMPTY_DIFF_SLICE`, `AZURE_DEVOPS_VIEWER_PERMISSIONS`, `EMPTY_ITEM`; lines 453–773 call all of these. Per instructions "Use what part 1 defines; do not redefine it", this slice cannot compile standalone.
- **Unported CLIs/diff:** `AzureDevOpsPullRequestCli` (`listIterations`, `listLabels`, `listThreads`, `runPullRequestAction`, `updatePullRequest`, `setPullRequestReviewers`), `azureDevOpsDiff.ts` (`azureDevOpsFilePatch`, `azureDevOpsUnreadableFilePatch`, `formatAzureDevOpsDiffCursor`, `parseAzureDevOpsDiffCursor`, `MAX_DIFF_SLICE_BYTES`, `MAX_DIFF_SLICE_EDITS`, `MAX_DIFF_SLICE_FILES`, `byteLength`, `MAX_FILE_DIFF_EDITS`, `AzureDevOpsFileTexts`), `azureDevOpsPullRequestJson` types (`AzureDevOpsChangeEntry`, `AzureDevOpsItemContent`, `AzureDevOpsIteration`, `AzureDevOpsPullRequest`, `AzureDevOpsRepositoryLocation`).
- **Contracts/generated types:** `SourceControlProviderKind`, `PullRequestCapabilities`, `PullRequestViewerPermissions`, `PullRequestProviderError`/`PullRequestProviderFailure`, `ProviderChangeRequest*` (detail/activity/summary), `ProviderDiffSlice`, `PullRequestProviderApi` — `Provider` mirrors exist in `server_pull_request_provider/mod.rs`, but `PullRequestCapabilities`/`SourceControlProviderKind` were previously found missing from generated `ortres-types` (#2128/#2093 findings); verify/generate before porting.
- **Effect concurrency/runtime:** `Effect.fn`, `Effect.forEach` concurrency 4, `Effect.catchTags` selective swallowing (NotFound/CommandFailed/ReadError -> null / empty map), `Effect.orElseSucceed`, `Effect.yieldNow` synchronous diff yields, `Effect.suspend`, blob batch prefetch/cursor, budget math with `Math.ceil`/`Math.max`/`Math.min` in `batchWidth()`, per-slice cursor encode/decode, LRU caches from part 1, `Effect.mapError(fail(operation))`; Rust needs async concurrency/tokio tasks or sequential semantics + error taxonomy mapping.

## Declarations in scope checklist (453–773)

The issue's declaration list is mostly local variable names (`headSha`, `changedFiles`, `checks`, `labels`, `detail`, `cursor`, `scope`, `iteration`, `listed`, `changes`, `sections`, `truncated`, `bytes`, `edits`, `index`, `full`, `batchWidth`, `blobs`, `blobsUntil`, `fromBlobs`, `slice`, `iterations`, `revisions`, `marked`); actual in-scope provider methods/behavior:
- `getChangeRequest` tail: `iterations` from `listIterations` (fallback `[]`), `headSha = iterations.at(-1)?.headCommit`, `changedFiles` (`location === null ? 0 : listLatestChanges(...).changes.length` fallback 0), `checks = readChecks` fallback `[]`, `labels` (`location === null ? pullRequest.labels : listLabels` fallback `pullRequest.labels`), `detail: ProviderChangeRequestDetail = { ...toChangeRequest(pullRequest), labels, body, ...(headSha undefined ? {} : {headSha}), changedFiles, mergedAt: state==="merged" ? closedAt : null, closedAt: state==="closed" ? closedAt : null, reviewers, checks, mergeCapabilities: {merge:true,squash:true,rebase:false}, viewerPermissions: AZURE_DEVOPS_VIEWER_PERMISSIONS, autoMergeEnabled, ...(autoMergeMethod undefined ? {} : {autoMergeMethod}) }`; `mapError(fail("getChangeRequest"))`.
- `getChangeRequestActivity`: location null -> `{comments:[],truncated:true}`; else `listThreads` -> `{comments,truncated:false}` fallback `{comments:[],truncated:true}`; map to `{comments, commentCount: comments.length, commentsTruncated: truncated, reviewThreads: [], commits: []}`.
- `getViewerPermissions`: constant `AZURE_DEVOPS_VIEWER_PERMISSIONS`.
- `getDiff`: cursor via `parseAzureDevOpsDiffCursor`; `diffScope`; null/invalid iteration -> `EMPTY_DIFF_SLICE`; `changesOf`; `batchWidth()` formula (`admits(left, spent) = ceil(left / max(1, spent / sections.length))`; min of concurrency, remaining files/bytes/edits, max 1); blob cache by lowercase object id; `fromBlobs` handles `changeKind` new/deleted -> `EMPTY_ITEM`, missing side -> null, `{oldContents, newContents, binary}`; prefetch batches of `BLOB_BATCH_FILES` via `readBlobs` with catch tags -> empty Map; `Effect.forEach` batch with concurrency 4 and per-file catch tags -> null (auth/rate-limit/CLI failures reach caller); yieldNow per result; unreadable file patch vs file patch; push section, add bytes/edits/truncated, index++; stop when bytes >= MAX_DIFF_SLICE_BYTES || edits + MAX_FILE_DIFF_EDITS > MAX_DIFF_SLICE_EDITS || sections.length >= MAX_DIFF_SLICE_FILES || file.abandoned; slice `{patch: sections.join(""), truncated, nextCursor: index >= changes.length ? null : formatAzureDevOpsDiffCursor({iterationId: iteration.id, fileIndex: index})}`; `mapError(fail("getDiff"))`.
- `getDiffFileContents`: `diffScope`, last iteration or `{oldContents:"", newContents:""}`; `readTexts` for `{changeKind: input.changeType, path: input.newPath, oldPath: input.oldPath}`; map error `getDiffFileContents`.
- `getFileRevisions`: empty paths -> `{revisions: Map}`; scope null -> empty; `listLatestChanges`; marked Set of paths; set `path -> objectId` for marked with non-null objectId; if !listed.truncated fill missing paths with `""`; map error `getFileRevisions`.
- `runAction`: `cli.runPullRequestAction` with `{cwd, number, action, ...(mergeMethod undefined?{}:{mergeMethod})}`; success null stays null; else `{...toSummary(pullRequest), autoMergeEnabled, ...(autoMergeMethod)}`; map error `runAction`.
- `updateChangeRequest`: `cli.updatePullRequest({cwd,number,title,body})`; map error.
- `listReviewerCandidates`: fail `PullRequestProviderError { provider: SourceControlProviderKind.make("azure-devops"), operation: "listReviewerCandidates", reason: "failed", detail: "Azure DevOps cannot say who may review a pull request." }`.
- `setReviewerRequest`: `cli.setPullRequestReviewers({cwd,number,reviewers: input.reviewers.map(r=>r.id), requested})`; map error.
- `comment`, `submitReview`, `replyToThread`, `setThreadResolution`, `setReaction`: `unsupported(operation)` (part 1 helper); provider return closes `makeAzureDevOpsPullRequestProvider` (part 1 `make`).

## Tests

`AzureDevOpsPullRequestProvider.test.ts` has **16 `it.effect` cases** (headSha/file counting failure; locations/policies; spawn budget; blob batching/per-file fallback; new blob batch; later slice caching; unreadable runs; patch order; host refusal; byte ceiling; diff work budget; new file weight; continuing slice cursor; pull request identity). Most exercise part 2 methods through part 1 provider/mocks; they need part 1 + CLI/diff modules + Effect test harness. TS cases: 16, Rust cases: 0 (NOT DONE until dependencies exist); part 2 tests should cover all 16 in the combined module once ready.

## Blockers / questions

1. Wait for #2441, #2522, #2580, #1983, #2194, #2128; part 1 (#2580) must define shared types/helpers before head_sha.rs can use them.
2. Confirm/generate contract types (`PullRequestCapabilities`, `PullRequestViewerPermissions`, `SourceControlProviderKind`, `PullRequestProviderApi` etc.) in `ortres-types` or confirm reuse of `server_pull_request_provider/mod.rs` mirrors.
3. Rust mapping of Effect concurrency/catchTags/yieldNow/blob cache/budget cursor; `Math.ceil`/`max`/`min` numbers vs `usize`/bytes overflow checks; error taxonomy.
4. Branch `feat/2612-azure-devops-pr-provider-part2`; docs-only, no Rust code written; PR uses `Refs #2612`.

— Ortres
