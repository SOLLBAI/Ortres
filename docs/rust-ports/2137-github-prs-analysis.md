# X982 `gitHubPullRequests.ts` — Rust port analysis

Snapshot: `origin/main` at `60bb93274` (2026-12-19). Issue: #2137. Target: `rust/crates/ortresd/src/forge/source_control_github/server_git_hub_pull_requests.rs`.

Branch note: the worktree started at older local tag `v0.1.9-beta.1` (`c7ff95224`); it was fast-forwarded to `origin/main` (`60bb93274`) before analysis.

**Result: BLOCKED by the declared dependency #1999 and by listed-available helpers that are not ported.** This branch is docs-only (`feat/2137-github-pull-requests`); no Rust code is drafted.

## Dependency and helper status

| Dependency | State | Evidence |
| --- | --- | --- |
| #1999 X1093 `pullRequestUtils.ts` (declared `Depends on`) | **OPEN / In progress** | Issue state `open` / `In progress`; PR #3264 merged `server_pull_request_utils.rs` (`trim_optional_string`, `is_commit_sha`, `to_iso_utc`, `normalize_ref_name`, `normalize_host`), but the issue remains open with a follow-up blocker comment: PR #3384 is a draft partial fix for `toIsoUtc`, Node/Effect parity is incomplete (e.g. `June 17, 2026`), and the typed result/hand-back boundary must be settled before forge paths consume it. Per issue rule 1 (“If any box is not merged yet, stop and report BLOCKED”), #2137 stops here. |
| `packages/shared/src/schemaJson.ts` `decodeJsonResult` (listed as covered by #1130) | **Not ported in Rust** | Targeted search across `rust/crates` finds no `decode_json_result` / `from_lenient_json`; only a separate private `ortresd/src/lenient_json.rs` and strict `task_folder.rs` exist. `decodeGitHubPullRequestList` wraps `decodeJsonResult(Schema.Array(Schema.Unknown))`. |
| `PositiveInt`, `TrimmedNonEmptyString` (contracted schema validators) | **Not generated in `ortres-types`** | Targeted search finds no `PositiveInt`/`TrimmedNonEmptyString` struct/type in `ortres-types`; their trim-on-decode and positive-int validation behavior must be reproduced or generated. |
| `DateTime.Utc` / `OptionFromNullOr(DateTimeUtcFromString)` | No direct Rust equivalent in `ortres-types` | Rust `jiff` is available in `ortresd`; port should map `updatedAt` to `Option<Option<jiff::Timestamp>>` (null vs absent vs string) while preserving parse-failure semantics of `DateTimeUtcFromString`. |

## Declarations in scope checklist

- `NormalizedGitHubPullRequestRecord`: `number`, `title`, `url`, `baseRefName`, `headRefName`, optional `headSha`, `state: "open"|"closed"|"merged"`, optional `isDraft`, optional `closedAt: string|null`, optional `mergedAt: string|null`, `updatedAt: Option<DateTime.Utc>`, optional `isCrossRepository`, optional `headRepositoryNameWithOwner: string|null`, optional `headRepositoryOwnerLogin: string|null`.
- `GitHubPullRequestSchema` (Effect Struct):
  - required: `number: PositiveInt`, `title`/`url`/`baseRefName`/`headRefName`: `TrimmedNonEmptyString`;
  - optional: `headRefOid: NullOr(String)` (optional here, missing allowed), `state: NullOr(String)`, `isDraft: Boolean`, `closedAt: NullOr(String)`, `mergedAt: NullOr(String)`, `updatedAt: OptionFromNullOr(DateTimeUtcFromString)`;
  - optional `isCrossRepository: Boolean`;
  - optional `headRepository: NullOr({ nameWithOwner?: NullOr(String), name?: NullOr(String) })` (gh < 2.47 omits `nameWithOwner`);
  - optional `headRepositoryOwner: NullOr({ login?: NullOr(String) })`.
  - Note field name uses camelCase JSON (`baseRefName`, `headRefName`, `headRefOid`, `isDraft`, `closedAt`, `mergedAt`, `updatedAt`, `isCrossRepository`, `headRepository`, `nameWithOwner`, `headRepositoryOwner`).
- `normalizeGitHubPullRequestState(input)`: `normalizedState = input.state?.trim().toUpperCase()`; merged when `typeof input.mergedAt === "string" && input.mergedAt.trim().length > 0` OR `normalizedState === "MERGED"`; else closed when `"CLOSED"`; else open. (Case-insensitive, trims surrounding whitespace; empty/whitespace mergedAt does not imply merged.)
- `normalizeGitHubPullRequestRecord(raw)`:
  - `explicitNameWithOwner = trimOptionalString(raw.headRepository?.nameWithOwner)`; `headRepositoryName = trimOptionalString(raw.headRepository?.name)`;
  - `headRepositoryOwnerLogin = trimOptionalString(headRepositoryOwner?.login) ?? (explicitNameWithOwner?.includes("/") ? explicitNameWithOwner.split("/")[0] ?? null : null)`;
  - `headRepositoryNameWithOwner = explicitNameWithOwner ?? (ownerLogin && headRepositoryName ? "${ownerLogin}/${headRepositoryName}" : null)`;
  - `headSha = trimOptionalString(raw.headRefOid)`; include `headSha` only when present;
  - state via `normalizeGitHubPullRequestState(raw)`; include `isDraft: true` only when raw is `true`; `closedAt: raw.closedAt ?? null`, `mergedAt: raw.mergedAt ?? null`, `updatedAt: raw.updatedAt ?? Option.none()`; include `isCrossRepository` only when boolean; include `headRepositoryNameWithOwner`/`headRepositoryOwnerLogin` only when truthy/non-null.
- `decodeGitHubPullRequestList = decodeJsonResult(Schema.Array(Schema.Unknown))` — decodes JSON string as array of unknown; TS Result failure carries SchemaError Cause.
- `decodeGitHubPullRequestEntry = Schema.decodeUnknownExit(GitHubPullRequestSchema)` — decodes a single entry into an Exit (success/failure).
- `decodeGitHubPullRequestEntries(entries)`: loops entries; for each successful decode pushes `normalizeGitHubPullRequestRecord(value)`; skips malformed entries silently.
- `decodeGitHubPullRequestListJson(raw)`: `Result.map(decodeGitHubPullRequestList(raw), decodeGitHubPullRequestEntries)` — returns `Result<Vec<NormalizedGitHubPullRequestRecord>, SchemaError cause>`; array decode failures propagate as Err; entry decode failures are skipped.

## Tests (required)

`packages/source-control-github/src/server/gitHubPullRequests.test.ts` has **2 `it` cases**:
1. `names a fork's head repository from its owner when gh leaves nameWithOwner out` — input row with `isCrossRepository: true`, `headRepository: { id: "R_1", name: "t3code" }` (no `nameWithOwner`), `headRepositoryOwner: { login: "binbandit" }`; expects first record to contain `headRepositoryNameWithOwner: "binbandit/t3code"`, `headRepositoryOwnerLogin: "binbandit"`.
2. `reads lowercase closed and merged states` — rows with `state` `"closed"`, `"merged"`, `"open"` (no mergedAt); expects mapped states `["closed", "merged", "open"]`.

Both use `decodeGitHubPullRequestListJson` and `Result.getOrThrow` (decode must succeed). Port both as Rust tests with identical JSON inputs/expectations once unblocked.

## Blockers and questions (beyond declared dependency)

1. **#1999 open/in progress:** even though `trim_optional_string` already exists in `server_pull_request_utils.rs`, the issue rule blocks on the unchecked dependency; the #1999 blocker comment says timestamp parity and hand-back boundary are unresolved. Wait for #1999 Done (and confirm whether this port may consume `trim_optional_string`/`to_iso_utc` semantics as-is).
2. **`decodeJsonResult` missing:** port it to `ortres-shared` (the issue lists #1130 as available but no Rust helper exists) or explicitly allow `serde_json` decoding with a Rust error type mapping the `Result` failure channel. For `decodeGitHubPullRequestEntry`/`Entries`, an `Exit` equivalent is `Result<NormalizedGitHubPullRequestRecord, E>` filtered to successes; no named error needs to cross the public API for `decodeGitHubPullRequestListJson` if returning `Result<Vec<...>, E>` with a local/error type decision.
3. **Contract validators missing:** `PositiveInt` and `TrimmedNonEmptyString` are not generated in `ortres-types`; decide whether to generate/port those schema wrappers or add explicit validation/trimming in the target file (trim required before normalization; `title/url/baseRefName/headRefName` must be trimmed non-empty; `number` positive int).
4. **Date type:** `updatedAt` uses Effect `Option<DateTime.Utc>` with `Schema.DateTimeUtcFromString`; Rust `jiff::Timestamp` is available, but decide exact parse acceptance/rejection and whether malformed `updatedAt` fails the whole entry decode (yes in TS entry validation) vs drops the entry (entry decode fails -> entry is skipped). Need tests for malformed `updatedAt`/null/absent branches from the schema.
5. **Files:** only allowed target file `rust/crates/ortresd/src/forge/source_control_github/server_git_hub_pull_requests.rs` plus mod line in `main.rs` (`source_control_github` block). No file written in this docs-only PR.
6. **Verify when implemented:** `cargo fmt --check`, `cargo clippy --workspace -- -D warnings`, `cargo test -p ortresd`; tests must keep TS case count 2 = Rust case count 2 plus branch tests from code (validator/date branches).

— Ortres
