# X928 #2132 X939 #2133 X958 #2134 light analysis (refs #2132 #2133 #2134)

## Status
- X928 forgejoPullRequestJson BLOCKED by #1998 X907 pullRequestChecks dedupeChecks + #1999 X1093 pullRequestUtils toIsoUtc + #2003 X929 forgejoPullRequests forgejoHeadBranch
- X939 gitCafePullRequestJson lines 1-305 BLOCKED by #1998 X907 sortChecks + gitPatchPath #1296 already but still depends only on #1998 per issue
- X958 GitHubQuota BLOCKED by #1993 X901 SourceControlRateLimit SourceControlRateLimitPausedError, CredentialScope

All analysis only light per pool.

## X928 forgejoPullRequestJson.ts 295 lines

**Decls:** ForgejoUser login full_name avatar_url, ForgejoLabel id name color description, ForgejoRepository full_name permissions push admin archived allow_merge_commits allow_squash allow_rebase allow_fast_forward only allow_rebase_update default_delete_branch_after_merge, Branch ref label sha repo NullOr, ForgejoPullRequest number title body NullOr html_url user NullOr state draft flow merged mergeable is_locked head Branch base Branch merge_base merged etc merge_commit_sha merged_by additions deletions changed_files comments labels NullOr labels requested_reviewers, ForgejoComment id body user NullOr created_at updated_at NullOr html_url, ForgejoReview id body user state dismissed submitted_at html_url comments_count, ForgejoReviewComment extends Comment + path position original_position commit_id original_commit_id resolver NullOr, ForgejoCommit sha author NullOr commit message committer date parents [] stats additions deletions, ForgejoStatus id context status description NullOr target_url NullOr updated_at, ForgejoReaction content user NullOr, functions forgejoActor user?-> Actor login name avatarUrl, forgejoChangeRequest pr-> ProviderChangeRequest number title url author headBranch via forgejoHeadBranch(base) from #2003, baseBranch base.ref, headRepo head.repo full_name, state merged? merged closed? open else closed/open, isDraft draft ?? regex /^(?:\[WIP\]|WIP:)/i title, mergeability mergeable true? mergeable:unknown comment false covers drafts, additions deletions 0 default, createdAt toIsoUtc via #1999, closedAt mergedAt iso null handling, reviewRequestLogins requested_reviewers map login, labels map name color null desc null, forgejoComment Comment id String kind issue-comment author body createdAt editedAt if != etc url path null reviewState null, forgejoReview review id review:ID kind review reviewState DISMISSED if dismissed else REQUEST_CHANGES->CHANGES_REQUESTED COMMENT->COMMENTED else state, forgejoReviewThread oldSide = position 0 && original_position>0 line oldSide? original_position:position line>0?line:null side left/right isResolved resolver!=null isOutdated false comments [forgejoComment], forgejoCommit oid sha headline split \n [0] committedDate iso committer date authors [], additions deletions stats, forgejoCheckStatus private success failure error -> failure skipped->skipped warning->neutral default pending per comment Forgejo Actions job not run skipped cancelled failure, forgejoChecks statuses url -> dedupeChecks statuses map workflowName null at updated_at sequence id? check name context||check desc||null url parse target_url via URL.parse href ?? null status forgejoCheckStatus, FORGEJO_REACTIONS Record thumbs-up +1 etc 8 entries, forgejoReactions reactions viewer flatMap entries content emoji matching reactions filter content===emoji count matching length actors filter login!=viewer viewerHasReacted some viewer

**Schemas exact strings** must preserve full_name etc camelCase? They are snake_case fields from Forgejo API mirroring.

**Rust plan** server_forgejo_pull_request_json.rs: serde rename exact, enums for status etc, functions to iso, headBranch from other crate #2003.

**Tests:** forgejoPullRequestJson.test.ts port every case

## X939 gitCafePullRequestJson.ts lines 1-305 of 724

**Decls first 305:** Actor union local (kind local actorId handle TrimmedNonEmptyString displayName NullOr avatarUrl NullOr bot optional) | github (kind github actorId login TrimmedNonEmptyString avatarUrl NullOr accountType linkedProfile optional handle actorId) | unavailable kind actorId, PullState open closed merged, GitCafePull id TrimmedNonEmptyString number PositiveInt title TrimmedNonEmptyString state PullState draft Bool sourceBranch targetBranch headOid NullOr String author Actor createdAt IsoDateTime updatedAt version NonNegativeInt reviewers optional Array actor Actor labels optional name TrimmedNonEmptyString color NullOr String, GitCafePulls items Array Pull next NullOr String, GitCafePullDetail spread GitCafePull fields + description NullOr String closedAt mergedAt NullOr IsoDateTime sourceRepo NullOr owner name observedBaseOid mergeRoute native provider unsupported optional lockedAt NullOr viewerActorId mergeResultOid providerMerge optional NullOr mergedAt IsoDateTime mergeCommitOid observed etc capabilities comment review merge edit moderate bools, CommentCapabilities edit hide unhide delete resolve unresolve bools, GitCafeComment id TrimmedNonEmptyString threadId version NonNegativeInt optional author Actor body NullOr String createdAt IsoDateTime path NullOr String line NullOr Int (positive anchors review) side left right NullOr commitOid NullOr resolvedAt NullOr capabilities optional, GitCafeComments items Array next NullOr, GitCafeReviews items Array id author body NullOr verdict approve request_changes comment dismissedAt NullOr IsoDateTime createdAt, GitCafeCommits items Array oid summary time Finite truncated Bool next NullOr headOid String, GitCafeLabels items id TrimmedNonEmptyString name color description optional, GitCafeActorEntries items id actor, GitCafeReactions items subject kind issue issue_comment pull_request pull_request_comment id TrimmedNonEmptyString emoji union unicode value TrimmedNonEmptyString or custom id count PositiveInt viewerReactionId NullOr reactors Array Actor, GitCafeStack id number PositiveInt revision PositiveInt landingBase String members Array pullRequestNumber title state draft sourceBranch headOid optional position PositiveInt, GitCafeStackEnvelope stack NullOr Stack, GitCafeDiffFile path TrimmedNonEmptyString oldPath optional NullOr String status optional literals added deleted modified typeChanged conflicted renamed copied additions deletions binary tooLarge hunksOmitted isSubmodule oldOid newOid hunks optional Array oldStart oldLines newStart newLines lines Array origin content, GitCafeDiffFiles Array, GitCafeDiff items truncated optional Bool, GitCafeChecks items Array id optional NullOr provider etc name TrimmedNonEmptyString status queued in_progress completed conclusion NullOr String summary NullOr detailsUrl NullOr, GitCafePeople items handle displayName avatarUrl optional next, toPeople people host -> actors login handle name displayName avatarUrl via new URL avatar with https://host href

**Later lines 305-724** not in this task but needed context: remaining functions for converting to Provider types.

**Blocked:** #1998 sortChecks / dedupeChecks for checks sorting; gitPatchPath already covered #1296

**Rust:** mod.rs holds shared types as spec split; use TrimmedNonEmptyString etc mapping to String with validation; IsoDateTime.

## X958 GitHubQuota.ts 100 lines

**Decls:** RESERVE_RATIO 0.1, GitHubQuotaResource string alias, QuotaSnapshot limit remaining resetAtMs, quotaFromHeaders, GitHubQuota service admit host resource allowReserve? observe host headers, make, layer

**Behavior:**
- RESERVE_RATIO = 0.1 reserves 10%
- quotaFromHeaders headers Record<string string|undefined>: resource x-ratelimit-resource trim, limit x-ratelimit-limit Number, remaining x-ratelimit-remaining, reset x-ratelimit-reset Number, if !resource or !finite limit <=0 or !finite remaining <0 or !finite reset return null else return {resource limit remaining resetAtMs reset*1000}
- GitHubQuota service Context Service "@ortres/source-control-github/server/GitHubQuota"
- make Effect.gen: snapshots Ref Map<string,QuotaSnapshot> keyOf host resource scope = `${host.trim().toLowerCase()}\0${resource}\0${scope}` scope from SourceControlRateLimit.CredentialScope
- admit host resource options allowReserve: now currentTimeMillis, key via CredentialScope, snapshot get, if undefined or resetAtMs <= now return (admit), floor = allowReserve true? 1 : limit*RESERVE_RATIO, if remaining >= floor return else throw SourceControlRateLimitPausedError provider github host lower retryAt resetAtMs
- observe host headers quotaFromHeaders null return else key via CredentialScope, Ref.update: previous get, if previous && quota resetAtMs < previous resetAtMs return current (regional increase protection), else Map copy set quota limit remaining resetAtMs

**Deps:** #1993 X901 SourceControlRateLimit contains SourceControlRateLimitPausedError and CredentialScope (Effect ref)

**Tests:** GitHubQuota.test.ts cases for reserve logic, observe merging, reset handling

**Rust:** server_git_hub_quota.rs const RESERVE_RATIO 0.1, struct QuotaSnapshot, fn quota_from_headers, struct GitHubQuota with Ref equivalent tokio RwLock<HashMap>, methods admit returning Result, observe updating.

**Verify:** cargo fmt --check, clippy -D warnings, cargo test -p ortresd

## Files for full ports allowed:
- rust/crates/ortresd/src/forge/source_control_forgejo/server_forgejo_pull_request_json.rs
- rust/crates/ortresd/src/forge/source_control_gitcafe/server_git_cafe_pull_request_json/mod.rs
- rust/crates/ortresd/src/forge/source_control_github/server_git_hub_quota.rs
Only after deps merged; this doc respects light-only.

## Checklist
- [x] Read TS sources fully
- [x] Identify blocked deps #1998 #1999 #2003 #1993
- [x] Document schemas/functions exact strings for Rust
- [x] Write analysis md file
