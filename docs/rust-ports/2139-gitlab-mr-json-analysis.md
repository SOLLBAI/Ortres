# X1007 `gitLabMergeRequestJson.ts` lines 1–309 — Rust port analysis

Snapshot: `origin/main` at `60bb93274` (2026-12-19). Issue: #2139. Target: `rust/crates/ortresd/src/forge/source_control_gitlab/server_git_lab_merge_request_json/mod.rs`.

**Result: BLOCKED by the declared dependency #1999 and by listed-available/missing contract helpers.** This branch is docs-only (`feat/2139-gitlab-mr-json`); no Rust code is drafted.

## Dependency and helper status

| Dependency | State | Evidence |
| --- | --- | --- |
| #1999 X1093 `pullRequestUtils.ts` (declared `Depends on`) | **OPEN / In progress** | Issue state `open` / `In progress`; PR #3264 merged `server_pull_request_utils.rs` (`trim_optional_string`, `is_commit_sha`, `to_iso_utc`, `normalize_ref_name`, `normalize_host`), but the issue remains open with a follow-up blocker comment: PR #3384 is a draft partial fix for `toIsoUtc`, Node/Effect parity is incomplete, and the typed hand-back boundary is unresolved. Per rule 1, #2139 stops here. |
| `packages/shared/src/schemaJson.ts` `decodeJsonResult` (#1130 listed available) | **Not ported in Rust** | Targeted search across `rust/crates` finds no `decode_json_result`/`from_lenient_json`; only private `ortresd/src/lenient_json.rs` and strict `task_folder.rs`. Imports are in the TS header; later parts use `decodeJsonResult`/`decodeGitLabMergeRequestList`. |
| `TrimmedNonEmptyString` (and `PositiveInt` in later parts) | **Not generated in `ortres-types`** | Targeted search finds no `TrimmedNonEmptyString`/`PositiveInt` type in `ortres-types`; `RawCommitSchema.id` uses `TrimmedNonEmptyString` (trim-on-decode + non-empty validation). |
| Contract types imported from `@ortres/contracts` | **Not generated in `ortres-types`** | `PullRequestActor`, `PullRequestLabel`, `PullRequestMergeability`, `PullRequestState`, `PullRequestCheck`, `PullRequestCheckStatus`, `PullRequestComment`, `PullRequestCommit`, `PullRequestMergeCapabilities`, `PullRequestMergeMethod`, `PullRequestReaction`, `PullRequestReactionContent`, `PullRequestReferenceCandidate`, `PullRequestReviewDecision`, `PullRequestConversationThread`, `PullRequestReviewerCandidate`, `PullRequestChecksState` are absent from `ortres-types` (local mirrors exist only in part-1 provider/checks modules). Per rules list under QUESTIONS instead of copying. |

## Declarations in scope (lines 1–309) checklist

- **Raw schemas (Effect Schema Structs; JSON keys snake_case):**
  - `RawUserSchema`: optional `id: Int`, required `username: String`, optional `name: NullOr(String)`, optional `avatar_url: NullOr(String)`.
  - `RawPipelineSchema`: optional nullable `id: Int`, `project_id: Int`, `status: String`, `web_url: String`, `source: String`.
  - `RawTriggerJobSchema`: required `name: String`, optional nullable `allow_failure: bool`, `downstream_pipeline: RawPipelineSchema`.
  - `RawDiffRefs`: required `base_sha`, `head_sha`, `start_sha` strings.
  - `RawMergeRequestDiffRefs`: nullable `base_sha`, `head_sha`, `start_sha`.
  - `RawLabelRefSchema`: union of `String` or struct `{ name: String, color?: NullOr(String), description?: NullOr(String) }`.
  - `RawMergeRequestSchema`: required `iid: Int`, `title: String`, `web_url: String`, `source_branch: String`, `target_branch: String`, `created_at: String`, `updated_at: String`; optional nullable/optional fields `description`, `author: RawUserSchema`, `sha`, `state`, `draft: bool`, `work_in_progress: bool`, `detailed_merge_status`, `merge_status`, `has_conflicts: bool`, `merged_at`, `closed_at`, `reviewers: RawUserSchema[]`, `labels: RawLabelRefSchema[]`, `changes_count: String` (doc: GitLab reports `"1000+"` past limit), `head_pipeline: RawPipelineSchema`, `user: { can_merge?: bool }`, `merge_when_pipeline_succeeds: bool`, `auto_merge_enabled: bool`, `squash_on_merge: bool`, `squash: bool`, `diverged_commits_count: Int`, `source_project_id: Int`, `target_project_id: Int`, `allow_collaboration: bool`, `diff_refs: RawMergeRequestDiffRefs`.
  - `RawNoteSchema`: required `id: Int`, `created_at: String`; optional nullable `body`, `author`, `position: { new_path?: NullOr(String), old_path?: NullOr(String) }`, optional `system: bool`, `type: NullOr(String)`.
  - `RawDiscussionNoteSchema`: required `id: Int`, `created_at: String`; optional `body`, `author`, `system: bool`, `resolvable: bool`, `resolved: NullOr(bool)`, `position: { position_type?, new_path?, old_path?, new_line?: NullOr(Int), old_line?: NullOr(Int), base_sha?, start_sha?, head_sha? }`.
  - `RawDiscussionSchema`: `id: String`, optional nullable `notes: RawDiscussionNoteSchema[]`.
  - `RawDiffRefsSchema`: `{ diff_refs?: NullOr(RawDiffRefs) }`.
  - `RawRevertTargetSchema`: `title`, `state`, `target_branch` strings; optional nullable `merge_commit_sha`, `squash_commit_sha`.
  - `RawCommitSchema`: `id: TrimmedNonEmptyString`; optional nullable `title`, `committed_date`, `created_at`, `author_name`, `author_email`; optional `parent_ids: String[]`; optional nullable `stats: { additions?: Int, deletions?: Int }`.
  - `RawDiffSchema`: required `old_path`, `new_path`; optional nullable `a_mode`, `b_mode`, optional `new_file`, `renamed_file`, `deleted_file`, `diff: NullOr(String)`, `too_large: NullOr(bool)`, `collapsed: NullOr(bool)`.
  - `RawViewerSchema`: optional nullable `username`.
  - `RawProjectMergeSettingsSchema`: optional nullable `merge_method`, `squash_option`.
- **Interfaces:**
  - `GitLabMergeRequestListItem`: `number`, `title`, `url`, `author: PullRequestActor | null`, `headBranch`, `baseBranch`, `state: PullRequestState`, `isDraft`, `mergeability: PullRequestMergeability`, optional `rebaseRequired`, `additions`, `deletions`, `createdAt`, `updatedAt`, `reviewRequestLogins`, `labels: PullRequestLabel[]`.
  - `GitLabMergeRequestDetail extends GitLabMergeRequestListItem`: `body`, `changedFiles`, `mergedAt: string|null`, `closedAt`, `reviewers: PullRequestActor[]`, `checks: PullRequestCheck[]`, `viewerCanMerge`, optional `viewerCanDeleteBranch`, optional `viewerCanEditLabels`, `reviewerIds: number[]`, `reviewerUsers: (PullRequestActor & { id: number })[]`, optional `autoMergeEnabled`, `autoMergeMethod: PullRequestMergeMethod`, optional `divergedCommits`, `headSha`, `diffRefs?: GitLabDiffRefs` (referenced type is defined outside this slice/not in declaration list), `headPipeline?: { id, projectId }`, optional `maintainerCanModify`, `viewerCanEditMaintainerEdits`.
- **Helpers:**
  - `toActor(raw)`: `login = trimmed(raw?.username)`; null when null; else `{ login, name: trimmed(raw?.name), avatarUrl: trimmed(raw?.avatar_url) }` (note `name`/`avatarUrl` are nullable via trimmed returning `Option<String>`).
  - `toState(raw)`: merged when `trimmed(raw.merged_at)` non-null; else `raw.state?.trim().toLowerCase()`: `"merged"` -> merged, `"closed"` -> closed, default open.
  - `toMergeability(raw)`: `has_conflicts === true` -> `"conflicting"`; else `merge_status?.trim().toLowerCase()`: `"can_be_merged"` -> `"mergeable"`, `"cannot_be_merged"` -> `"conflicting"`, default `"unknown"`.
  - `toLabels(raw)`: flatMap; string -> trimmed name or skip, `{ name, color: null }`; object -> trimmed name or skip, `{ name, color: trimmed(color), description: trimmed(description) }`.
  - Boundary note: line 309 is the closing brace of `toLabels`; `toChangedFiles` starts at :310 (outside scope), so detail mapping helpers (`toChangedFiles`, `toPipelineStatus`, `toChecks`, etc.) are later parts and not in this task.

## Tests (required)

`packages/source-control-gitlab/src/server/gitLabMergeRequestJson.test.ts` has **55 `it`/`it.each` declarations** (with `it.each` expansions e.g. canceled/canceling, scheduled status trims, stage/job tables, check mappings, etc.) covering the full 2316-line file. Only cases whose exercised declarations are in lines 1–309 can be ported for part 1 (e.g. `reads a merge request as a change request`, `treats a merged timestamp as merged whatever the state says`, `reads the legacy draft flag`, `calls a conflicted merge request conflicting...`); remaining cases require later parts to be ported. Port every in-scope case with identical inputs/expectations once unblocked.

## Additional blockers/questions

1. **#1999 open/in progress** (primary blocker). Wait for Done and confirm `trim_optional_string` / `to_iso_utc` behavior parity before consuming.
2. **`decodeJsonResult` missing:** port to `ortres-shared` or approve `serde_json` decoding with a Rust error type for the `Result` channel (needed by later parts and decode helpers).
3. **Schema validation semantics:** `TrimmedNonEmptyString` (trim then reject empty) and later `PositiveInt` are not generated in `ortres-types`; decide generation vs explicit validation. Note `RawCommitSchema.id` trimming happens during decode (a padded id should yield trimmed valid value; blank should fail entry decode).
4. **Raw JSON has many optional/nullable fields, not camelCase:** use `#[serde(default)]` and `Option<Option<T>>` where absent vs null matters? In TS `Schema.optional(NullOr(...))` both absent and null parse; where downstream normalization only checks null/falsy, `Option<T>` is enough; preserve `squash`/`squash_on_merge`/`user.can_merge` optional booleans, `changes_count` string parsing later.
5. **Contract types missing** (`PullRequestActor`, `PullRequestLabel`, `PullRequestState`, `PullRequestMergeability`, etc.) — list under QUESTIONS; do not copy local mirrors in this file.
6. **Files:** only allowed target `rust/crates/ortresd/src/forge/source_control_gitlab/server_git_lab_merge_request_json/mod.rs` plus its mod line in `main.rs`; no Rust code written in this docs-only PR.

— Ortres
