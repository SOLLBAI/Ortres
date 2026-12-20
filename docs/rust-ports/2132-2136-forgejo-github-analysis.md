# X928, X939, X958, X967, X975 — Forgejo/GitCafe/GitHub JSON, quota and CLI process analysis

Snapshot: `origin/main` at `60bb93274` (2026-12-19). Scope: #2132 (X928), #2133 (X939), #2134 (X958), #2135 (X967), #2136 (X975).

Branch note: the worktree started at older local tag `v0.1.9-beta.1` (`c7ff95224`); it was fast-forwarded to `origin/main` (`60bb93274`) before reading/porting. #2134 is implemented in Rust; #2132 and #2136 are blocked by open #1999; #2133 and #2135 are docs-only with blockers listed below.

| Issue | TS source | Rust target | Declared deps | Status |
| --- | --- | --- | --- | --- |
| #2132 X928 | `packages/source-control-forgejo/src/server/forgejoPullRequestJson.ts` (295 lines) | `ortresd/src/forge/source_control_forgejo/server_forgejo_pull_request_json.rs` | #1998 merged PR #3351; #2003 merged PR #3310; **#1999 OPEN / In progress** | **BLOCKED** by #1999 |
| #2133 X939 | `packages/source-control-gitcafe/src/server/gitCafePullRequestJson.ts` lines 1–305 of 724 | `ortresd/src/forge/source_control_gitcafe/server_git_cafe_pull_request_json/mod.rs` | #1998 merged PR #3351; `gitPatchPath` #1296 | **BLOCKED** by missing generated contract/schema types |
| #2134 X958 | `packages/source-control-github/src/server/GitHubQuota.ts` (100 lines) | `ortresd/src/forge/source_control_github/server_git_hub_quota.rs` | #1993 merged PR #3379 | **IMPLEMENTED + tested** |
| #2135 X967 | `packages/source-control-github/src/server/gitHubCliProcess.ts` (63 lines) | `ortresd/src/forge/source_control_github/server_git_hub_cli_process.rs` | #1944 merged PR #3164; #1991 merged PR #3304 | **BLOCKED / QUESTION** — services not injectable in Rust |
| #2136 X975 | `packages/source-control-github/src/server/gitHubPullRequestJson.ts` lines 1–305 of 2012 | `ortresd/src/forge/source_control_github/server_git_hub_pull_request_json/mod.rs` | #1998 merged; **#1999 OPEN / In progress** | **BLOCKED** by #1999 + missing types/GraphQL ops |

## Dependency status

- **#1998** closed Done, merged PR #3351 (`ortresd/src/forge/source_control_core/server_pull_request_checks.rs`; public `pull_request_checks::PullRequestCheck { name, status, description, url }`, `rollup_check_statuses`, `sort_checks`, `dedupe_checks`). Note `dedupe_checks` takes a private tuple alias `CheckEntry = (PullRequestCheck, Option<String>, Option<String>, Option<i64>)` (same shape as TS `{ check, workflowName, at, sequence }`).
- **#2003** closed Done, merged PR #3310 (`server_forgejo_pull_requests.rs`; `forgejo_head_branch`, `to_forgejo_change_request`, `ForgejoPullRequestSchema`, `Branch`, `Repository`).
- **#1993** closed Done, merged PR #3379 (`server_source_control_rate_limit.rs`; `CredentialScope = str`, `SourceControlRateLimitPausedError { provider, host, retry_at }`, `make`, `layer`, `check`, `record_rate_limit`, etc.).
- **#1999 is NOT merged/closed:** state In progress. PR #3264 merged the file (`server_pull_request_utils.rs` with `trim_optional_string`, `is_commit_sha`, `to_iso_utc` returning `String`, `normalize_ref_name`, `normalize_host`), but the issue remains open with a follow-up blocker comment: PR #3384 is a draft partial fix and `toIsoUtc` behavior is not Effect/Node parity (e.g. named-month input `June 17, 2026` returns unchanged; cross-timezone semantics and RPC hand-back boundary unresolved). Per the issue rule “If any dependency box is not merged yet, stop and report BLOCKED”, #2132 and #2136 must stop here.
- **#1944** closed merged PR #3164 (`ortres-shared/src/host_process.rs`: `platform()`, `user_id()`, `environment()`, `home_directory()`).
- **#1991** closed merged PR #3304 (`server_source_control_host.rs`; flattened `SourceControlHost` trait with `run(SourceControlProcessInput) -> Result<SourceControlProcessOutput, Value>`, settings/git methods; errors are JSON `Value`; `SourceControlProcessInput.env: Option<HashMap<String, Option<String>>>`).

## #2134 X958 — `GitHubQuota.ts` (implemented)

Files changed: `rust/crates/ortresd/src/forge/source_control_github/server_git_hub_quota.rs`; mod line in `rust/crates/ortresd/src/main.rs` (`source_control_github` block: `#[path = "server_git_hub_quota.rs"] pub mod server_git_hub_quota;`).

| TS declaration | Rust item | Note |
| --- | --- | --- |
| `RESERVE_RATIO` | `pub const RESERVE_RATIO: f64 = 0.1` | exact |
| `GitHubQuotaResource` | `pub type GitHubQuotaResource = str` | TS `type GitHubQuotaResource = string`; used as `&GitHubQuotaResource` in `admit` |
| `QuotaSnapshot` | `pub struct QuotaSnapshot { limit, remaining, reset_at_ms: f64 }` | serde not needed (never serialized in TS) |
| `quotaFromHeaders` | `pub fn quota_from_headers(&HashMap<String, String>) -> Option<(String, QuotaSnapshot)>` | returns `(resource, snapshot)` for the TS intersection return; `Number(undefined)` -> `NaN` -> null; trimmed resource; finite/limit>0/remaining>=0 checks; `resetAtMs = reset * 1000` |
| `GitHubQuota` | `pub struct GitHubQuota` with `admit`/`observe` | class Context.Service -> explicit struct; `admit(&self, host, resource, allow_reserve: bool, credential_scope: &str) -> Result<(), SourceControlRateLimitPausedError>`; `observe(&self, host, headers, credential_scope: &str)`; key `host.trim().toLowerCase()\0resource\0scope`; reset window expiry; floor `1` for `allowReserve` else `limit * 0.1`; `observe` ignores older window (`quota.resetAtMs < previous.resetAtMs`), replaces equal/newer; provider string `"github"` (because `SourceControlProviderKind` is not generated in `ortres-types` and the Rust paused error uses `String`) |
| `make` | `pub fn make() -> GitHubQuota` | uses system clock closure; tests use 2099 reset |
| `layer` | `pub fn layer() -> GitHubQuota` | same constructor as `make` |

Tests: TS `GitHubQuota.test.ts` has **4 cases** (`it.effect`): background reserve refusal per quota/account, latest balance in window / ignore older window, interactive reserve but not empty quota, no local spend on free 304. Ported as 4 Rust tests with same inputs/expected values plus 1 extra header-validation/trimming branch test (**TS cases: 4, Rust cases: 5 incl. extra branch test**). `RESET = Date.parse("2099-08-13T14:00:00Z")` = `4090312800000`.

Verify (run in `rust/`):
- `cargo fmt --check` passed.
- `cargo clippy -p ortresd --all-targets -- -D warnings` passed.
- `cargo test -p ortresd server_git_hub_quota` passed: 5 passed, 0 failed.

## #2132 X928 — `forgejoPullRequestJson.ts` (blocked)

- **Blocker:** #1999 is open/in progress (see above); `forgejoPullRequestJson.ts` imports `toIsoUtc` from `source-control-core/server/pullRequestUtils` and its tests include timestamp normalization (`createdAt: "2026-10-10T19:52:40.000Z"`, edit comparisons in UTC ms). Porting now would bake in the incomplete `to_iso_utc` that #1999/#3384 says must not be consumed by RPC/forge paths until parity and hand-back boundary exist.
- **Additional gaps/notes:** imports generated contract types `PullRequestActor`, `PullRequestCheck`, `PullRequestCheckStatus`, `PullRequestComment`, `PullRequestCommit`, `PullRequestReaction`, `PullRequestReactionContent`, `PullRequestReviewThread`, and `ProviderChangeRequest`; targeted search shows these are not generated in `ortres-types` (local mirrors exist in `server_pull_request_provider/mod.rs` and `server_pull_request_checks.rs`, but per rules do not copy). `forgejoChecks` uses `new URL(target_url, pullRequestUrl)?.href` (Rust `url` crate available in `ortresd`; preserve optional null on parse failure), `dedupe_checks` expects the private `CheckEntry` tuple shape, `forgejoCommit` uses `message.split("\n")[0] ?? ""`, `forgejoReactions` iterates `FORGEJO_REACTIONS` object order and filters actors `login !== viewer`, `forgejoComment` omits `editedAt` when equal to `createdAt`.
- Tests: `forgejoPullRequestJson.test.ts` has 5 `it`/`it.each` declarations (with `it.each` expansions for comments/editedAt and reviews/dismissed) covering `forgejoActor`, `forgejoComment`, `forgejoReview`, `forgejoHeadBranch` re-export? and timestamp cases; port every expanded case once unblocked.
- No Rust code written. Suggested order: wait for #1999 to close with completed `toIsoUtc`/typed result, then resolve generated contract types and port.

## #2133 X939 — `gitCafePullRequestJson.ts` lines 1–305 (blocked)

- **Dep #1998 is merged**, and `gitPatchPath` (#1296) is listed as available.
- **Blockers/questions beyond declared depends:**
  - TS imports contract types `PullRequestActor`, `PullRequestCheck`, `PullRequestChecksState`, `PullRequestComment`, `PullRequestReaction`, `PullRequestReactionContent`, `PullRequestReviewerCandidate`, `PullRequestReviewThread`, `PullRequestViewerPermissions`; none are generated in `ortres-types` (local mirrors exist only in `server_pull_request_provider/mod.rs`/checks module for a subset). `toPeople` returns `ReadonlyArray<PullRequestActor>`; per rule list under QUESTIONS rather than copy.
  - Effect Schema validators imported from contracts (`IsoDateTime`, `NonNegativeInt`, `PositiveInt`, `TrimmedNonEmptyString`) are not present as Rust validators; the 18 JSON schemas in lines 1–305 (`Actor` union local/github/unavailable, `GitCafePull*`, `GitCafeComments/Reviews/Commits/Labels/ActorEntries/Reactions/Stack/StackEnvelope/DiffFile/DiffFiles/Diff/Checks/People`) depend on trim/positive/non-negative/ISO validation behavior and `Schema.Literals` unions; a serde-only port must reproduce trim-on-decode semantics (e.g. `TrimmedNonEmptyString` trims during decode) and reject invalid values, not just deserialize.
  - `ProviderChangeRequest`, `ProviderChangeRequestActivity`, `ProviderChangeRequestStack`, `ProviderDiffSlice` imported from `PullRequestProvider.ts` are likewise not generated contracts (part-1 mod.rs uses local mirrors; lines 1–305 import them for later typed helpers).
  - `toPeople` uses `new URL(person.avatarUrl, "https://${host}").href` (Rust `url` crate handles URL resolution; verify percent/relative behavior).
  - `sortChecks` from #1998 is available; `quoteGitPatchPath` from #1296 is listed available (verify Rust `ortres-shared` helper location before use).
- Tests: `gitCafePullRequestJson.test.ts` has 18 test declarations (with `it.each` expansions for timestamp/null and origins etc.) covering lines beyond 305 too; part 1 can only port cases for in-scope declarations until later parts exist.
- No Rust code written.

## #2135 X967 — `gitHubCliProcess.ts` (blocked/question)

- **Deps #1944 and #1991 are merged.** Rust has `host_process::{platform(), user_id(), environment()}`, `SourceControlHost` trait (flattened, no separate `process` service), and `SourceControlProcessInput.env: Option<HashMap<String, Option<String>>>`, `SourceControlProcessOutput`.
- **Blockers:** faithfully porting `makeGhProcess` needs injectable equivalents of `FileSystem.exists/readFileString`, `HostProcess.Environment/Platform/UserId`, and `SourceControlHost`'s `process` service. Rust `host_process` functions are static real-host reads (no test service override), `SourceControlHost` exposes `run` directly on the trait, and `makeGhProcess` returns an anonymous `{ run }` object (no named TS interface). The two TS tests (`gitHubCliProcess.test.ts`, **2 `it.effect` cases, each with multiple assertions**) inject `FileSystem.layerNoop` (path exists/read/unreadable), `HostProcess` services (`platform:"darwin"`, `userId:1000`, `Environment`), and `TestSourceControlHost` recording `env`. Porting as a Rust function would require adding a parameter/closure context and either a wrapper type or `impl Fn` return (`SourceControlHost` integration), which changes the TS-mapped signature and introduces names not in the TS declarations; needs a maintainer/API decision.
- **Portable behavior to preserve once seam is chosen:** `SESSION_ADDRESS_PREFIX = "DBUS_SESSION_BUS_ADDRESS="`; `noBusToDiscover`: darwin or `user_id == None` -> false; `runtimeDir = /run/user/{uid}`; if `exists("{runtimeDir}/bus")` succeeds -> false, but any exists error is treated as true (`orElseSucceed(true)`) -> so unreadable/missing bus path proceeds only when exists returns false, while an error returns true -> returns false entirely? TS: `if (yield* fileSystem.exists(...).pipe(Effect.orElseSucceed(() => true))) return false;` so read error/true both return false, only explicit false continues; `readFileString("{runtimeDir}/dbus-session")` error -> `""`; must start with prefix else true; strip trailing `\n`/`\r` loop until at prefix length; returns `end === prefix.length` (empty address means missing). `run`: address = if `input.env` has key `DBUS_SESSION_BUS_ADDRESS` then its value (including undefined/null? TS env type `Record<string,string|undefined>` and object has key -> could be undefined), else host environment's `DBUS_SESSION_BUS_ADDRESS`; if truthy and !== `"autolaunch:"` pass input through; else compute noBusToDiscover; if missing, merge `env: { ...input.env, DBUS_SESSION_BUS_ADDRESS: "disabled:" }` (note when input.env undefined, spread gives object with only disabled); else input unchanged. Tests assert spawned env address (`"disabled:"` or `undefined`/`"unix:path=/tmp/bus"`), including spawnAddress clearing host address (`""`) leading to disabled.
- No Rust code written; docs-only pending service/injection design.

## #2136 X975 — `gitHubPullRequestJson.ts` lines 1–305 (blocked)

- **Blockers:** #1999 is open/in progress (uses `trimOptionalString` / `trimmed` from `pullRequestUtils` in `toReactions`; issue `Depends on` not merged -> stop). In addition:
  - Generated contract types `PullRequestPreview`, `PullRequestCheck`, `PullRequestCheckStatus`, `PullRequestChecksState`, `PullRequestComment`, `PullRequestCommit`, `PullRequestFileViewedState`, `PullRequestLabel`, `PullRequestMergeCapabilities`, `PullRequestMergeMethod`, `PullRequestMergeQueueRemoval`, `PullRequestOmittedFileStat`, `PullRequestMergeability`, `PullRequestReaction`, `PullRequestReactionContent`, `PullRequestReviewCommentDraft`, `PullRequestReviewDecision`, `PullRequestReviewPosition`, `PullRequestReviewThread`, `PullRequestReviewVerdict`, `PullRequestReviewerCandidate`, `PullRequestReviewerCandidateList`, `PullRequestReviewerKind`, `PullRequestLabelCandidate`, `PullRequestLabelCandidateList`, `PullRequestState`, `PullRequestThreadComment`, `PullRequestStackMembership`, `PullRequestActor`, `PullRequestReferenceCandidate` are missing from `ortres-types` (same gap as #2128); do not copy.
  - `toPullRequestPreview` (in scope) calls `toActor` and `toState`, which are defined later at `gitHubPullRequestJson.ts:428` and `:477` — outside lines 1–305/Declarations; rules say use declarations in scope only / stop at unported call and list NOT DONE, so `toPullRequestPreview` cannot be complete in part 1.
  - GraphQL schema/operation types imported from `../../schema/github.graphql.ts`, `pullRequestBatches.graphql.ts`, `pullRequestListings.graphql.ts`, `pullRequestMutations.graphql.ts`, `pullRequestReads.graphql.ts`, `pullRequestReviews.graphql.ts`, and `ProviderChangeRequestSummary` from `PullRequestProvider.ts` have no Rust ports; `React`/`GraphQL` types missing.
  - `decodeJsonResult` from `schemaJson.ts` (#1130 listed available) is not ported in Rust (no `decode_json_result`/`from_lenient_json`; used by later parts of this file).
  - `sortChecks`/`dedupeChecks`/`rollupCheckStatuses` exist from #1998 in `server_pull_request_checks.rs`.
- **In-scope declarations checklist:** `ActorFields`, `ListItemFields`, `LabelFields`, `ReviewRequestFields`, `LatestReviewFields`, `WorkflowRunFields`, `CheckFields`, `PageInfoFields` (serde structs with optional nullable fields, camelCase field names); `nodesOf` (filter null nodes); `REACTION_CONTENT_BY_GITHUB` (8 mappings), `GITHUB_REACTION_BY_CONTENT` reverse, `gitHubReactionContent`; `toReactions` (normalize viewer lowercase, trim/uppercase group.content lookup, logins filtered by `"login" in node`/trimmed, `count = max(totalCount, logins.len())`, skip <=0, actors exclude viewer case-insensitively, `viewerHasReacted`); `RawWorkflowRunsSchema`/`RawPullRequestFileSchema` serde; `toPullRequestPreview`; `PULL_REQUEST_SEARCH_MAX_ROWS = 100`; `pageRows` (`Math.trunc`, clamp 1..=100; negative/NaN handling); `toPullRequestNodeId`; `isSubjectOfPullRequest` (expected/actual null comparison, __typename branches IssueComment/PullRequestReviewComment/PullRequestReview/PullRequestReviewThread/fallback node.id).
- Tests: `gitHubPullRequestJson.test.ts` has 58 test declarations covering all 2012 lines; part-1-relevant first cases include `toReactions`/preview/checks near the end; port every in-scope case once unblocked.
- No Rust code written.

## Questions / next steps

1. **#2132/#2136:** wait for #1999 to be closed with completed `toIsoUtc` behavior (and typed hand-back boundary); also decide generated contract strategy for the missing `PullRequest*` types and port GraphQL schema/ops + `decodeJsonResult` before #2136.
2. **#2133:** add/wire generated contract types and validation semantics for `IsoDateTime`, `TrimmedNonEmptyString`, `PositiveInt`, `NonNegativeInt`; decide how marked schema validation errors map to `Result` in Rust; confirm `gitPatchPath` Rust helper location.
3. **#2135:** decide the Rust seam for `makeGhProcess` (explicit injected host/process/fs context vs `SourceControlHost` extension); then port `SESSION_ADDRESS_PREFIX`, `no_bus_to_discover`, and `run` with the 2 TS test cases.
4. **#2134:** implementation adapts `options.allowReserve` to a `bool` argument and `CredentialScope` to an explicit `&str`; provider string is `"github"` because `SourceControlProviderKind` is missing from `ortres-types` (if generated later, map to it).
5. Verification already run for #2134 (`cargo fmt --check`, `cargo clippy -p ortresd --all-targets -- -D warnings`, `cargo test -p ortresd server_git_hub_quota`: 5 passed).

— Ortres
