# X967 #2135 X975 #2136 X982 #2137 light analysis (refs #2135 #2136 #2137)

## Status
- X967 gitHubCliProcess 63 lines BLOCKED #1944 HostProcess Environment Platform UserId + #1991 SourceControlHost process
- X975 gitHubPullRequestJson 1-305 of 2012 BLOCKED #1998 pullRequestChecks dedupeChecks rollup + #1999 pullRequestUtils trimmed
- X982 gitHubPullRequests 134 lines BLOCKED #1999 pullRequestUtils trimOptionalString

All light analysis only.

## X967 gitHubCliProcess.ts 63 lines

**Decls:** SESSION_ADDRESS_PREFIX "DBUS_SESSION_BUS_ADDRESS=", makeGhProcess

**Behavior:**
- const SESSION_ADDRESS_PREFIX = "DBUS_SESSION_BUS_ADDRESS="
- makeGhProcess Effect.gen: get SourceControlHost.process, FileSystem, HostProcess Environment Platform UserId
- noBusToDiscover Effect.gen: if platform darwin or userId undefined return false; runtimeDir /run/user/${userId}; if exists `${runtimeDir}/bus` exists OR elseSucceed true then return false (godbus takes bus socket if stat finds anything, but only uses dbus-session when reads DBUS_SESSION_BUS_ADDRESS=<addr> else autolaunch); readFileString `${runtimeDir}/dbus-session` orElse "" ; if !startsWith prefix return true (no address); trim trailing \n \r loop while end>prefix.len && session[end-1] newline => end--; return end === prefix len (empty address)
- return { run: (input) => address = input.env?.DBUS_SESSION_BUS_ADDRESS ?? environment.DBUS_SESSION_BUS_ADDRESS; if address && address != autolaunch: return process.run(input); else noBusToDiscover flatMap missing => process.run(missing? {input env {.. DBUS_SESSION_BUS_ADDRESS disabled:} } : input) }
Comment explains gh reads keyring through godbus autolaunches dbus-launch daemon outlives gh when no session bus configured WSL headless leaks until inotify out.

**Rust plan** server_git_hub_cli_process.rs: const SESSION_ADDRESS_PREFIX, struct GhProcess with process dependency, method no_bus_to_discover checking fs exists /run/user/uid/bus and dbus-session file startsWith prefix and trailing newline trim, run logic env address handling autolaunch: vs disabled:
- Needs FileSystem equivalent tokio fs exists, read_to_string
- Needs HostProcess Platform UserId Environment

**Tests:** gitHubCliProcess.test.ts cases for missing bus etc

**Verify:** cargo fmt, clippy, test -p ortresd

## X975 gitHubPullRequestJson.ts lines 1-305 of 2012

**Decls in scope first 305:** ActorFields login name avatarUrl __typename, ListItemFields number title url author etc headRefName baseRefName state isDraft mergeable reviewDecision additions deletions createdAt updatedAt mergedAt reviewRequests latestReviews labels statusCheckRollup, LabelFields name color description, ReviewRequestFields login slug name, LatestReviewFields state isMinimized, WorkflowRunFields event runNumber workflow id, CheckFields name context status conclusion state description detailsUrl targetUrl workflowName workflowRun startedAt completedAt isRequired, PageInfoFields hasNextPage endCursor, nodesOf function, REACTION_CONTENT_BY_GITHUB map THUMBS_UP->thumbs-up etc 8 entries, GITHUB_REACTION_BY_CONTENT reverse map, gitHubReactionContent function, toReactions groups viewer, normalizedViewer lower, reactions array groups filtering, RawWorkflowRunsSchema id name html_url status, RawPullRequestFileSchema filename status previous_filename patch additions deletions, toPullRequestPreview result repo pullRequest null check author toActor state toState, PULL_REQUEST_SEARCH_MAX_ROWS 100, pageRows min max trunc 1..100, toPullRequestNodeId, isSubjectOfPullRequest expected vs actual __typename IssueComment PullRequestReviewComment etc comparison, etc later file review submission schema etc not in first 305 but noted.

Partial content 1-305 detailed:
- nodesOf extracts nodes flatMap null filter
- REACTION_CONTENT_BY_GITHUB 8 entries THUMBS_UP THUMBS_DOWN LAUGH HOORAY CONFUSED HEART ROCKET EYES mapping
- GITHUB reversal map
- gitHubReactionContent returns mapping
- toReactions: normalizedViewer lower ?? null, for groups ?? [] trimmed content upper lookup REACTION_CONTENT_BY_GITHUB skip undefined, logins nodesOf reactors flatMap login in node trimmed, count max totalCount vs logins length skip <=0, actors filter if viewer null else lower != viewer, push {content count actors viewerHasReacted}
- RawWorkflowRunsSchema struct workflow_runs Array id Int name html_url status optional
- RawPullRequestFileSchema filename status previous_filename patch additions deletions optional
- toPullRequestPreview result repository pullRequest null->null else spread + author toActor + state toState
- PULL_REQUEST_SEARCH_MAX_ROWS =100 comment Search rejects first>100 EXCESSIVE_PAGINATION
- pageRows trunc 1..100 min max
- toPullRequestNodeId result repo pullRequest id ?? null
- isSubjectOfPullRequest: expected repo pullRequest id, node __typename IssueComment => pullRequest.id, PullRequestReviewComment => reviewCommentPullRequest.id, PullRequestReview => reviewPullRequest.id, PullRequestReviewThread => threadPullRequest.id else node.id, returns expected!=null && actual!=null && equal

**Deps:** pullRequestUtils trimmed, pullRequestChecks dedupe rollup

**Rust mod.rs** should hold shared types as per split spec, reuse mod definitions.

**Tests:** gitHubPullRequestJson.test.ts many cases.

## X982 gitHubPullRequests.ts 134 lines

**Decls:** NormalizedGitHubPullRequestRecord number title url baseRefName headRefName headSha? state open closed merged isDraft? closedAt? mergedAt? updatedAt Option DateTime.Utc isCrossRepository? headRepositoryNameWithOwner? headRepositoryOwnerLogin?, GitHubPullRequestSchema PositiveInt TrimmedNonEmptyString etc number title url baseRefName headRefName headRefOid optional NullOr String state optional NullOr String isDraft optional Bool closedAt mergedAt optional NullOr String updatedAt optional OptionFromNullOr DateTimeUtcFromString isCrossRepository optional Bool headRepository optional NullOr nameWithOwner optional NullOr String name optional NullOr, headRepositoryOwner optional NullOr login optional NullOr, normalizeGitHubPullRequestState func input state? mergedAt? normalized uppercase if mergedAt trimmed len>0 OR state MERGED => merged else if CLOSED => closed else open, normalizeGitHubPullRequestRecord raw: headRepositoryNameWithOwner from trimOptionalString raw.headRepository?.nameWithOwner, headRepositoryName trimOptionalString name, owner login trimOptionalString headRepositoryOwner login ?? split explicit / first part, headRepositoryNameWithOwner = explicit ?? (owner && name ? owner/name : null), headSha trimOptionalString headRefOid, return record number title url baseRefName headRefName headSha? state via normalize, isDraft true only, closedAt raw??null mergedAt raw??null updatedAt raw??Option.none, isCrossRepository if boolean spread, headRepositoryNameWithOwner if present spread, headRepositoryOwnerLogin if present, decodeGitHubPullRequestList decodeJsonResult Array Unknown, decodeGitHubPullRequestEntry decodeUnknownExit Schema, decodeGitHubPullRequestEntries loop Exit success push normalized, decodeGitHubPullRequestListJson raw string Result.map list -> entries

**Behavior exact strings:** gh <2.47 omits headRepository.nameWithOwner comment

**Deps:** #1999 trimOptionalString, schemaJson decodeJsonResult #1130 already

**Rust:** server_git_hub_pull_requests.rs struct Normalized record, schema mapping serde, normalize fn uppercase trim.

**Tests:** gitHubPullRequests.test.ts

## Verify all
cd rust; cargo fmt --check; cargo clippy --workspace -D warnings; cargo test -p ortresd
