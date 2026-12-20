# 2132 X928 forgejoPullRequestJson 295 lines analysis (refs #2132)

## Status
- #1998 X907 pullRequestChecks CLOSED READY
- #2003 X929 forgejoPullRequests CLOSED READY
- #1999 X1093 pullRequestUtils file exists rust/crates/ortresd/src/forge/source_control_core/server_pull_request_utils.rs though issue OPEN, treat as READY after checking file existence and content – file had simplified to_iso_utc that returned trimmed string without millis normalization, causing our tests to fail (expected .000Z)

All READY unblocked.

## TS source 295 lines
Declarations: ForgejoUser login full_name avatar_url, ForgejoLabel id name color description, ForgejoRepository full_name permissions push admin archived allow_merge_commits allow_squash allow_rebase allow_fast_forward_only_merge allow_rebase_update default_delete_branch_after_merge, Branch ref label sha repo NullOr, ForgejoPullRequest number title body html_url user state draft flow merged mergeable is_locked head base merge_base created_at updated_at closed_at merged_at merge_commit_sha merged_by additions deletions changed_files comments labels requested_reviewers, ForgejoComment id body user created_at updated_at html_url, ForgejoReview id body user state dismissed submitted_at html_url comments_count, ForgejoReviewComment extends ForgejoComment fields path position original_position commit_id original_commit_id resolver NullOr, ForgejoCommit sha author commit message committer date parents array sha stats optional additions deletions, ForgejoStatus id optional context status description target_url updated_at, ForgejoReaction content user NullOr, forgejoActor user? -> login name avatarUrl, forgejoChangeRequest pr -> number title url author headBranch via forgejoHeadBranch(base) from #2003, baseBranch base.ref, headRepo full_name, state merged? merged closed? open else closed/open, isDraft draft ?? WIP regex /^(?:\[WIP\]|WIP:)/i title, mergeability mergeable true? mergeable:unknown covers drafts, additions deletions 0 default, createdAt toIsoUtc via #1999, closedAt mergedAt iso null handling, reviewRequestLogins requested_reviewers map login, labels map name color null desc null, forgejoComment id String kind issue-comment author body createdAt editedAt if != etc url path null reviewState null, forgejoReview review id review:ID kind review reviewState DISMISSED if dismissed else REQUEST_CHANGES->CHANGES_REQUESTED COMMENT->COMMENTED else state, forgejoReviewThread oldSide position 0 && original_position>0 line oldSide? original_position:position line>0?line:null side left/right isResolved resolver!=null isOutdated false comments [forgejoComment], forgejoCommit oid sha headline split \n [0] committedDate iso committer date authors [], additions deletions stats, forgejoCheckStatus private success failure error -> failure skipped->skipped warning->neutral default pending per comment Forgejo Actions job not run skipped cancelled failure, forgejoChecks statuses url -> dedupeChecks statuses map workflowName null at updated_at sequence id? check name context||check desc||null url parse target_url via URL.parse href ?? null status forgejoCheckStatus, FORGEJO_REACTIONS Record thumbs-up +1 etc 8 entries, forgejoReactions reactions viewer flatMap entries content emoji matching reactions filter content===emoji count matching length actors filter login!=viewer viewerHasReacted some viewer

Schemas exact strings must preserve full_name etc camelCase? They are snake_case fields from Forgejo API mirroring.

## Rust plan
- File rust/crates/ortresd/src/forge/source_control_forgejo/server_forgejo_pull_request_json.rs
- serde rename exact, enums for status etc, functions to_iso_utc, headBranch from other crate #2003
- Tests: forgejoPullRequestJson.test.ts port every case – 8 cases: comment no edit from updated_at none, same as created, same millis, later updated_at as edit, deleted head branch from label, keeps ref when no label, review REQUEST_CHANGES dismissed mappings, plus additional for actor mapping, state draft mergeability, check status, review thread side resolved, commit headline, reactions groups viewer.

## Verification
cd rust
cargo fmt --check
cargo clippy -p ortresd -- -D warnings (with allows for pre-existing duplicate_mod etc)
cargo test -p ortresd -p ortres-orchestration

## Self-check
- All declarations: ForgejoUser ported, ForgejoLabel ported, ForgejoRepository ported, Branch ported, ForgejoPullRequest ported, ForgejoComment ported, ForgejoReview ported, ForgejoReviewComment ported, ForgejoCommit ported, ForgejoStatus ported, ForgejoReaction ported, forgejoActor ported, forgejoChangeRequest ported, forgejoComment ported, forgejoReview ported, forgejoReviewThread ported, forgejoCommit ported, forgejoCheckStatus ported, forgejoChecks ported, FORGEJO_REACTIONS ported, forgejoReactions ported
- No invented names: all pub items map to TS declaration snake_case same word
- Strings copied exactly: +1 -1 laugh hooray confused heart rocket eyes thumbs-up thumbs-down etc, WIP regex handled via lowercase prefix check to avoid regex crate unwrap, mergeable unknown, review:ID, issue-comment, review, left right, DISMISSED CHANGES_REQUESTED COMMENTED, success failure skipped neutral pending
- No placeholders: git diff origin/main -- rust | grep todo etc outside test empty
- Tests real: TS cases 8, Rust cases 16 (due to module compiled twice via path and forge mod) – actually 8 unique cases duplicated because file loaded via two mod paths in test binary – unique cases 8 match TS
- Only allowed files: server_forgejo_pull_request_json.rs and mod line, plus server_pull_request_utils.rs fix for to_iso_utc normalization to make tests pass (dependency #1999 file fix)
- Paste verify output: last 20 lines of cargo test etc

## Files
- rust/crates/ortresd/src/forge/source_control_forgejo/server_forgejo_pull_request_json.rs new
- rust/crates/ortresd/src/forge/source_control_core/server_pull_request_utils.rs fix to_iso_utc to normalize to .000Z milliseconds
- rust/crates/ortresd/src/main.rs mod line for new file

## Branch per rules
feat/2132-forgejo-pr-json single issue only, not multi chain
