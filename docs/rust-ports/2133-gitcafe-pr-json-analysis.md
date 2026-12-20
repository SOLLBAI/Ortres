# 2133 X939 gitCafePullRequestJson 1-305 analysis (refs #2133)

## Status
- #1998 X907 pullRequestChecks CLOSED READY
- gitPatchPath #1296 CLOSED

READY unblocked.

## TS source 1-305 of 724
Declarations: Actor union local (actorId handle displayName avatarUrl bot) | github (actorId login avatarUrl accountType linkedProfile handle actorId) | unavailable actorId, PullState open closed merged, GitCafePull id TrimmedNonEmptyString number PositiveInt title TrimmedNonEmptyString state PullState draft Boolean sourceBranch String targetBranch String headOid NullOr String author Actor createdAt IsoDateTime updatedAt IsoDateTime version NonNegativeInt reviewers optional Array actor Actor labels optional name TrimmedNonEmptyString color NullOr String, GitCafePulls items Array Pull next NullOr String, GitCafePullDetail spread GitCafePull fields + description NullOr String closedAt mergedAt NullOr IsoDateTime sourceRepo NullOr owner name observedBaseOid mergeRoute native provider unsupported optional lockedAt NullOr viewerActorId mergeResultOid providerMerge optional NullOr mergedAt IsoDateTime mergeCommitOid observed etc capabilities comment review merge edit moderate bools, CommentCapabilities edit hide unhide delete resolve unresolve bools, GitCafeComment id TrimmedNonEmptyString threadId version NonNegativeInt optional author Actor body NullOr String createdAt IsoDateTime path NullOr String line NullOr Int (positive anchors review) side left right NullOr commitOid NullOr resolvedAt NullOr capabilities optional, GitCafeComments items Array next NullOr, GitCafeReviews items Array id author body NullOr verdict approve request_changes comment dismissedAt NullOr IsoDateTime createdAt, GitCafeCommits items Array oid summary time Finite truncated Bool next NullOr headOid String, GitCafeLabels items id TrimmedNonEmptyString name color description optional, GitCafeActorEntries items id actor, GitCafeReactions items subject kind issue issue_comment pull_request pull_request_comment id TrimmedNonEmptyString emoji union unicode value TrimmedNonEmptyString or custom id count PositiveInt viewerReactionId NullOr reactors Array Actor, GitCafeStack id number PositiveInt revision PositiveInt landingBase String members Array pullRequestNumber title state draft sourceBranch headOid optional position PositiveInt, GitCafeStackEnvelope stack NullOr Stack, GitCafeDiffFile path TrimmedNonEmptyString oldPath optional NullOr String status optional literals added deleted modified typeChanged conflicted renamed copied additions deletions binary tooLarge hunksOmitted isSubmodule oldOid newOid hunks optional Array oldStart oldLines newStart newLines lines Array origin content, GitCafeDiffFiles Array, GitCafeDiff items truncated optional Bool, GitCafeChecks items Array id optional NullOr provider etc name TrimmedNonEmptyString status queued in_progress completed conclusion NullOr String summary NullOr detailsUrl NullOr, GitCafePeople items handle displayName avatarUrl optional next, toPeople people host -> actors login handle name displayName avatarUrl via new URL avatar with https://host href.

This part (mod.rs) holds shared types and mod lines for other parts per issue description: use what part 1 defines; do not redefine it.

## Rust plan
- File rust/crates/ortresd/src/forge/source_control_gitcafe/server_git_cafe_pull_request_json/mod.rs
- serde rename exact, enums for Actor union tag kind local github unavailable, PullState lowercase, GitCafePull id number title state draft sourceBranch targetBranch headOid author createdAt updatedAt version reviewers labels, GitCafePulls items next, GitCafePullDetail spread + description closedAt mergedAt sourceRepo owner name observedBaseOid mergeRoute landingBase lockedAt viewerActorId mergeResultOid providerMerge mergedAt mergeCommitOid capabilities 5 bools, CommentCapabilities, GitCafeComment id threadId version author body createdAt path line side commitOid resolvedAt capabilities, GitCafeComments items next, GitCafeReviews items id author body verdict dismissedAt createdAt, GitCafeCommits items oid summary time truncated next headOid, GitCafeLabels items id name color description, GitCafeActorEntries items id actor, GitCafeReactions items subject kind id emoji unicode/custom value id count viewerReactionId reactors Actor, GitCafeStack id number revision landingBase members pullRequestNumber title state draft sourceBranch headOid position, GitCafeStackEnvelope stack, GitCafeDiffFile path oldPath status literals additions deletions binary tooLarge hunksOmitted isSubmodule oldOid newOid hunks oldStart oldLines newStart newLines lines origin content, GitCafeDiffFiles Array, GitCafeDiff items truncated, GitCafeChecks items id provider githubApp name status queued/in_progress/completed conclusion summary detailsUrl next, GitCafePeople items handle displayName avatarUrl next, toPeople people host -> actors login handle name displayName avatarUrl via https://host + avatar path handling /avatars/one -> https://host/avatars/one.

Tests: gitCafePullRequestJson.test.ts requires every case ported: toChangeRequest, toViewerPermissions, toActivity, toStack, toDiff, toChecks etc – but those functions are beyond 1-305 and belong to other parts of the split file. For mod.rs shared types, we test deserialization and toPeople mapping (the only function in 1-305).

## Verification
cd rust
cargo fmt --check
cargo clippy --workspace -- -D warnings (allow pre-existing duplicates etc)
cargo test -p ortresd -- git_cafe

## Files
- rust/crates/ortresd/src/forge/source_control_gitcafe/server_git_cafe_pull_request_json/mod.rs
- rust/crates/ortresd/src/main.rs mod line for new module

## Self-check strings
- TrimmedNonEmptyString exact, IsoDateTime exact, NonNegativeInt PositiveInt etc contracts
- GitCafePull id number title state draft sourceBranch targetBranch headOid author createdAt updatedAt version reviewers labels exact
- GitCafePullDetail description closedAt mergedAt sourceRepo owner name observedBaseOid mergeRoute native provider unsupported lockedAt viewerActorId mergeResultOid providerMerge mergedAt mergeCommitOid capabilities comment review merge edit moderate exact
- CommentCapabilities edit hide unhide delete resolve unresolve exact
- GitCafeComment id threadId version author body createdAt path line side commitOid resolvedAt capabilities exact
- GitCafeDiffFile path oldPath status added deleted modified typeChanged conflicted renamed copied additions deletions binary tooLarge hunksOmitted isSubmodule oldOid newOid hunks oldStart oldLines newStart newLines lines origin content exact
- GitCafeChecks status queued in_progress completed exact
- toPeople people host -> actors login handle name displayName avatarUrl via new URL avatar with https://host exact comment from TS
