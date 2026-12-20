# X1015 `gitLabMergeRequests.ts` — Rust port analysis

Snapshot: `origin/main` at `60bb93274` (2026-12-19). Issue: #2141. Target: `rust/crates/ortresd/src/forge/source_control_gitlab/server_git_lab_merge_requests.rs`.

**Result: BLOCKED by the declared dependency #1999 and by listed-available/missing contract helpers.** This branch is docs-only (`feat/2141-gitlab-merge-requests`); no Rust code is drafted.

## Dependency and helper status

| Dependency | State | Evidence |
| --- | --- | --- |
| #1999 X1093 `pullRequestUtils.ts` (declared `Depends on`) | **OPEN / In progress** | Issue state `open` / `In progress`; PR #3264 merged `server_pull_request_utils.rs` (`trim_optional_string`, `is_commit_sha`, `to_iso_utc`, `normalize_ref_name`, `normalize_host`), but issue reopened with a blocker comment that `toIsoUtc` parity is incomplete and #3384 is draft; typed hand-back boundary unresolved. Rule 1 requires stop. |
| `packages/shared/src/schemaJson.ts` `decodeJsonResult` (#1130 listed available) | **Not ported in Rust** | Targeted search across `rust/crates` finds no `decode_json_result`/`from_lenient_json`; only private `ortresd/src/lenient_json.rs` and strict `task_folder.rs`. Used by `decodeGitLabMergeRequestList` and `decodeGitLabMergeRequest`. |
| `PositiveInt`, `TrimmedNonEmptyString` | **Not generated in `ortres-types`** | Targeted search finds no such types in `ortres-types`; used on `iid`, `title`, `web_url`, `source_branch`, `target_branch` with trim-on-decode/positive validation semantics. |
| `DateTime.Utc` / `OptionFromNullOr(DateTimeUtcFromString)` | No direct Rust equivalent in generated types | `updated_at` maps to `Option<DateTime.Utc>`; Rust `jiff::Timestamp` is available; absent vs null vs string and parse failure semantics must be decided (in TS, `OptionFromNullOr(DateTimeUtcFromString)` accepts null -> none, optional absent -> default none, invalid string -> decode failure -> entry skipped). |

## Declarations in scope checklist

- `NormalizedGitLabMergeRequestRecord`: `number`, `title`, `url`, `baseRefName`, `headRefName`, optional `headSha`, `state: "open"|"closed"|"merged"`, optional `isDraft`, optional `closedAt: string|null`, optional `mergedAt: string|null`, `updatedAt: Option<DateTime.Utc>`, optional `isCrossRepository`, optional `headRepositoryNameWithOwner: string|null`, optional `headRepositoryOwnerLogin: string|null`, optional `unresolvedSourceProjectId: number` (set when cross-repository MR names its source project only by id).
- `GitLabProjectReferenceSchema`: optional `path_with_namespace: string`, `pathWithNamespace: string`, `namespace: NullOr({ path?: string, full_path?: string, fullPath?: string })`.
- `GitLabMergeRequestSchema`: required `iid: PositiveInt`, `title: TrimmedNonEmptyString`, `web_url: TrimmedNonEmptyString`, `source_branch: TrimmedNonEmptyString`, `target_branch: TrimmedNonEmptyString`; optional nullable `sha: NullOr(String)`, `state: NullOr(String)`, optional `draft: bool`, `work_in_progress: bool`, optional nullable `closed_at`, `merged_at`, optional `updated_at: OptionFromNullOr(DateTimeUtcFromString)`, optional nullable `source_project_id: Number`, `target_project_id: Number` (JSON numbers; note TS `Schema.Number` accepts finite numbers; IDs could be int-valued numbers), optional nullable `source_project`/`target_project: GitLabProjectReferenceSchema`.
- `normalizeGitLabMergeRequestState(state)`: `state?.trim().toLowerCase()`; `"merged"` -> merged; `"closed"` -> closed; else open.
- `projectPathWithNamespace(project)`: `trimOptionalString(path_with_namespace) ?? trimOptionalString(pathWithNamespace)` if truthy returns explicit; else `trimOptionalString(namespace.full_path) ?? trimOptionalString(namespace.fullPath) ?? trimOptionalString(namespace.path)` returned (may be null). Note fallback order.
- `ownerLoginFromPathWithNamespace(pathWithNamespace)`: `const [owner] = path.split("/") ?? []`, `trimOptionalString(owner)` (no `/` -> whole string trimmed; empty/null -> null).
- `normalizeGitLabMergeRequestRecord(raw)`:
  - compute `sourceProjectPath`, `targetProjectPath`;
  - `isCrossRepository`: if both `source_project_id` and `target_project_id` are `number` -> `!==`; else if both project paths non-null -> lower-case `!==`; else `undefined`;
  - `headRepositoryOwnerLogin = ownerLoginFromPathWithNamespace(sourceProjectPath)`;
  - `headSha = trimOptionalString(raw.sha)`;
  - mapped fields: `number: iid`, `title`, `url: web_url`, `baseRefName: target_branch`, `headRefName: source_branch`; include `headSha` only when truthy;
  - `state` via normalize; include `isDraft: true` only when `raw.draft === true || raw.work_in_progress === true`; `closedAt: raw.closed_at ?? null`, `mergedAt: raw.merged_at ?? null`, `updatedAt: raw.updated_at ?? Option.none()`;
  - include `isCrossRepository` only when boolean; include `headRepositoryNameWithOwner` only when sourceProjectPath truthy; include `headRepositoryOwnerLogin` only when truthy;
  - include `unresolvedSourceProjectId: raw.source_project_id` only when `isCrossRepository === true && !sourceProjectPath && typeof raw.source_project_id === "number"`.
- `withSourceProjectPath(record, sourceProjectPath)`: destructure/remove `unresolvedSourceProjectId`; recompute owner login from `sourceProjectPath`; return resolved record plus `headRepositoryNameWithOwner` only when path truthy and `headRepositoryOwnerLogin` only when truthy (existing values from old path are replaced/omitted only via spread order; if sourceProjectPath null, previous `headRepositoryNameWithOwner`/`headRepositoryOwnerLogin` remain because only overrides are spread! Check TS: `return { ...resolved, ...(sourceProjectPath ? { headRepositoryNameWithOwner: sourceProjectPath } : {}), ...(headRepositoryOwnerLogin ? { headRepositoryOwnerLogin } : {}) };` — yes old fields are NOT deleted when null; `unresolvedSourceProjectId` is always removed).
- `decodeGitLabMergeRequestList = decodeJsonResult(Schema.Array(Schema.Unknown))`.
- `decodeGitLabMergeRequest = decodeJsonResult(GitLabMergeRequestSchema)`.
- `decodeGitLabMergeRequestEntry = Schema.decodeUnknownExit(GitLabMergeRequestSchema)`.
- `decodeGitLabMergeRequestListJson(raw)`: decode List; on success loop entries, decode entry via Exit; skip failures; push normalized; return success array; on list failure return failure Cause.
- `decodeGitLabMergeRequestJson(raw)`: decode single; on success normalize and return success; else return failure.

## Tests (required)

No TS test file (`packages/source-control-gitlab/src/server/gitLabMergeRequests.test.ts` does not exist). Write Rust tests from the code's own branches (state normalization, project path fallback chain, owner split, cross-repo id/path precedence, draft/work_in_progress, unresolved source id, `withSourceProjectPath` removal/override, list/single decode success/failure/skip) using values from constants/messages.

## Blockers / questions

1. **#1999 open/in progress** (primary rule blocker); wait for Done and confirm `trim_optional_string` parity.
2. **`decodeJsonResult` missing:** port to `ortres-shared` or approve `serde_json` with a Rust error type for the Result failure channel (no `Cause<SchemaError>` equivalent in generated Rust).
3. **Schema validators/date:** decide generation/implementation of `TrimmedNonEmptyString`, `PositiveInt`, and `OptionFromNullOr(DateTimeUtcFromString)` -> `Option<Option<jiff::Timestamp>>` or `Option<jiff::Timestamp>`; preserve trimming of required string fields before normalization and entry-skip on invalid required fields/updated_at.
4. **No contract types imported** (unlike #2139); only helpers/validators missing, so once #1999 + decoder are resolved this file is portable.
5. **Files:** only target `rust/crates/ortresd/src/forge/source_control_gitlab/server_git_lab_merge_requests.rs` plus its mod line in `main.rs`; no Rust code written in this docs-only PR.

— Ortres
