# X984 `githubStackActions.ts` — Rust port analysis

Snapshot: `origin/main` at `e46e5c815` (2026-12-19). Issue: #2614. Target: `rust/crates/ortresd/src/forge/source_control_github/server_github_stack_actions.rs`.

**Result: BLOCKED by open `Depends on` issues and unported GitHub REST/GraphQL/stack modules.** This branch is docs-only (`feat/2614-github-stack-actions`); no Rust code is drafted. Selected as a free unclaimed issue after #2119 was already implemented in open PR #3416 (branch `feat/2117-2122-bounded-remote-theme`).

## Dependency status

| Dependency | State | Evidence |
| --- | --- | --- |
| #2455 X960 `GitHubRest.ts` | Open / Backlog (no linked PRs) | Not ported; `api.rest(...)` service missing. |
| #2456 X969 `gitHubGraphQlClient.ts` | Open / Backlog | `GitHubGraphQlAuth` layer, `batchKey`, `call` missing. |
| #2136 X975 `gitHubPullRequestJson.ts` 1–305 | Open / Backlog | `decodePullRequestStacksJson`, `toCanWrite` missing. |
| #2203/#2205/#2206/#2207/#2208/#2209 X976–X981 remaining `gitHubPullRequestJson.ts` slices | Open / Backlog | Not ported. |
| #2586 X985 `githubStackRebase.ts` | Open / Backlog | `cascadeRebaseStack`, `GitHubStackRebaseConflictError`/`GitHubStackRebaseGitError` missing. |
| `packages/contracts` imports (`PullRequestAction`, `PullRequestMergeMethod`, `PullRequestStackHead`) | Verify generated Rust | Previous findings: `PullRequestAction`/`PullRequestStackHead`/`PullRequestMergeMethod` were missing from `ortres-types` (#2128), and `ProviderDriverKind`/similar were absent; generate or list under QUESTIONS. |
| `effect/graphql` + `stackActions.graphql.ts` | Not ported | `GraphQLClient.make`, `GraphQLResolver.aliased/request`, `RequestResolver.batchN`, generated `StackActionsGraphQLGroup.middleware`, `GraphQLClientError`; Rust has no GraphQL client/batching/resolver infrastructure. |

Per rule 1, #2614 stops here: all dependency boxes are unchecked/open with no linked PRs.

## Declarations in scope checklist (274 lines)

- `stackErrorIdentity` schema/fields: `{ repository: String, number: Int, stackNumber: Int }`.
- Tagged errors (tag = class name; exact messages):
  - `GitHubStackChangedError` (+ `completed: Int`): `completed > 0 ? "The stack changed at PR #${number} after ${completed} layers. Earlier updates remain on GitHub. Refresh it before trying again." : "The stack changed. Refresh it before trying again."`.
  - `GitHubStackUnsupportedError`: `"This operation is not supported for this stack."`.
  - `GitHubStackResponseInvalidError` (+ optional `cause` Defect): `"GitHub returned an unreadable stack operation response."`.
  - `GitHubStackMergeRejectedError` (+ `cause` Defect): `"GitHub refused the stack merge. Check the stack's branch rules and merge requirements."`.
  - `GitHubStackMergePendingError`: `"The merge is still running on GitHub. Check its status there before submitting another request."`.
  - `GitHubStackPermissionError`: `"You cannot update every branch in this stack. Check write access and fork maintainer permissions before retrying."`.
  - `GitHubStackRebaseFailedError` (+ `completed: Int`, `cause: Defect`): cause Error with non-empty message -> cause.message; else `"Stack rebase stopped at PR #${number} after ${completed} layers. Earlier updates remain on GitHub; resolve the failing layer before retrying."`.
  - `GitHubStackActionError` union of the 7.
- `MergeResponse`: struct `{ status: "pending"|"merged"|"enqueued"|"failed", details: { uuid?: String, message?: String } }`; `decodeMergeResponse = Schema.decodeEffect(Schema.fromJsonString(MergeResponse))` (JSON string parse + schema validation; failure wrapped as ResponseInvalid with cause).
- `runGitHubStackAction(input: { cwd, repository, host, number, stackNumber, expectedStackHeads?, action, mergeMethod? })`:
  - gets `GitHubRest` api; `identity = {repository, number, stackNumber}`;
  - action not in `merge`/`update-branch`/`enable-auto-merge` -> `GitHubStackUnsupportedError`;
  - REST GET `repos/${repository}/stacks?pull_request=${number}` operation `"runGitHubStackAction"`; `decodePullRequestStacksJson(read.body)` failure -> `GitHubStackResponseInvalidError { ...identity, cause: decoded.failure }`;
  - locate `targetIndex` by layer.number, validate `stack.number === stackNumber`, target exists, and for `update-branch` target must be last layer; else `GitHubStackChangedError { ...identity, completed: 0 }`;
  - `affectedLayers = update-branch ? stack.layers : stack.layers.slice(0, targetIndex + 1)`; `open = affectedLayers.filter(layer.state !== "merged")`; non-update-branch target.state must be "open" else Unsupported;
  - expectedStackHeads: required, same length as open, unique numbers, every open layer has headSha and matches expected number+headSha; else Changed `{completed:0}`;
  - `open.length === 0 || open.some(state !== "open")` -> Unsupported;
  - **update-branch:** split repository owner/name; GraphQL client via `StackActionsGraphQLGroup.middleware(GitHubGraphQlAuth)` provided `GitHubGraphQlClient.layer`; aliased `PullRequestBranchAccess` resolver with `batchKey`, batchN(open.length); per open layer requests concurrent unbounded; `GitHubGraphQlClient.call({host, operation:"runGitHubStackAction", allowReserve:true})`; `GraphQLClientError` -> ResponseInvalid; check every access repository PR has headRepository and (`maintainerCanModify || toCanWrite(viewerPermission)`) else Permission; `mergedHeadSha = stack.layers[stack.layers.indexOf(open[0]) - 1]?.headSha`; `cascadeRebaseStack({host, repository, base: stack.base, layers: open.map({number, headBranch, headSha}), ...(mergedHeadSha)})`; map rebase Conflict/Git errors at `cause.number/completed` to `GitHubStackRebaseFailedError { ...identity, number: cause.number, completed: cause.completed, cause }`, other errors pass through; return.
  - non-update-branch: any open layer draft -> Unsupported; `enable-auto-merge` returns void (caller arms via mutation); merge:
    - REST PUT `repos/${repository}/pulls/${number}/merge-async` body `{merge_method: input.mergeMethod ?? "merge", merge_action: "default", sha: target.headSha}`; decode request.body via `decodeMergeResponse` (error -> ResponseInvalid with cause);
    - deadline `Clock.currentTimeMillis + 5*60_000`; while result.status === "pending" and now < deadline: uuid = details.uuid missing -> ResponseInvalid; sleep `min(1_000 * 2 ** attempt, 10_000)`; REST GET `.../merge-async/${encodeURIComponent(uuid)}`; decode; after loop pending -> MergePending; failed -> MergeRejected { ...identity, cause: result }; else merged/enqueued return void.
- Types/effects: Effect.fn, GraphQL batching/aliases, Clock/sleep, Schema decode, REST service.

## Tests

`packages/source-control-github/src/server/githubStackActions.test.ts` has **9 `it.effect` cases**:
1. submits one atomic merge with reviewed head and respects merge queue (:196)
2. merges through selected layer without including later draft layers (:208)
3. rejects stale reviewed heads below selected middle layer (:234)
4. does not merge from an already merged layer (:247)
5. retains stack identity and rejection response without message (:263)
6. refuses entire rebase before mutation when later fork denies write access (:281)
7. allows fork that explicitly permits maintainer updates (:302)
8. rebases for a GitHub App, which GitHub gives no permission to read (:317)
9. rebases open layers bottom to top in a scratch clone, each onto one below (:333)

They inject mock REST/GraphQL layers and a scratch clone/rebase harness; blocked until REST/GraphQL/rebase/PR JSON modules exist. TS cases: 9, Rust cases: 0 (NOT DONE until unblocked).

## Blockers / questions

1. Wait for #2455 (`GitHubRest`), #2456 (`gitHubGraphQlClient`), #2136 + #2203/#2205–#2209 (`gitHubPullRequestJson`), #2586 (`githubStackRebase`); generate/verify contract types (`PullRequestAction`, `PullRequestMergeMethod`, `PullRequestStackHead`).
2. Define Rust GraphQL client/batching/alias resolver mapping (`effect/graphql`, `RequestResolver.batchN`, generated `StackActionsGraphQLGroup` middleware) and REST service seam; `decodePullRequestStacksJson`/`toCanWrite` from #2136.
3. Rust error/defect mapping for `cause instanceof Error && cause.message` in `GitHubStackRebaseFailedError`; clock/sleep polling loop and merge-async response validation.
4. Branch `feat/2614-github-stack-actions`; docs-only, no Rust code written; PR uses `Refs #2614`.

— Ortres
