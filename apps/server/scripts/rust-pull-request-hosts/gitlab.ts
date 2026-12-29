import type { SourceControlProcessInput } from "@ortres/source-control-core/server/SourceControlHost";
import { driver } from "@ortres/source-control-gitlab/server/driver";

import type { Forge, ForgeCase, Json, Reply } from "./forge.ts";

const sha = (digit: string) => digit.repeat(40);
const base = sha("a");
const head = sha("b");
const start = sha("c");
const at = "2026-07-01T10:00:00.000Z";
const later = "2026-07-02T10:00:00.000Z";

const user = (id: number, username: string, name: string | null = null) => ({
  id,
  username,
  name,
  avatar_url: name === null ? null : `https://gitlab.example.test/${username}.png`,
});
const ada = user(1, "ada", "Ada");
const bob = user(2, "bob");
const bot = user(3, "review-bot", "Review bot");

const mergeRequest = (more: Json = {}): Json => ({
  iid: 7,
  title: "Add the café page",
  web_url: "https://gitlab.example.test/acme/web/-/merge_requests/7",
  description: "What it does.",
  author: ada,
  assignees: [bob],
  source_branch: "feature",
  target_branch: "main",
  sha: head,
  state: "opened",
  draft: false,
  detailed_merge_status: "mergeable",
  merge_status: "can_be_merged",
  has_conflicts: false,
  created_at: at,
  updated_at: later,
  merged_at: null,
  closed_at: null,
  reviewers: [bob],
  labels: ["bug", "area::web"],
  changes_count: "3",
  head_pipeline: {
    id: 90,
    project_id: 5,
    status: "running",
    web_url: "https://gitlab.example.test/acme/web/-/pipelines/90",
    source: "push",
  },
  user: { can_merge: true },
  merge_when_pipeline_succeeds: false,
  diverged_commits_count: 2,
  source_project_id: 5,
  target_project_id: 5,
  diff_refs: { base_sha: base, head_sha: head, start_sha: start },
  ...more,
});

const note = (id: number, author: Json, body: string, more: Json = {}) => ({
  id,
  body,
  author,
  created_at: at,
  system: false,
  ...more,
});
const position = (more: Json = {}) => ({
  position_type: "text",
  new_path: "src/a.ts",
  old_path: "src/a.ts",
  new_line: 2,
  old_line: null,
  base_sha: base,
  start_sha: start,
  head_sha: head,
  ...more,
});
const notes = [
  note(11, ada, "A remark"),
  note(12, bot, "On a line", { type: "DiffNote", position: position() }),
  note(13, bob, "assigned to @bob", { system: true }),
  note(14, bob, "   "),
  note(15, bob, "A finding"),
];
const discussions = [
  { id: "d1", notes: [note(12, bot, "On a line", { resolvable: true, position: position() })] },
  {
    id: "d2",
    notes: [
      note(16, ada, "On an old line", {
        resolvable: true,
        resolved: true,
        position: position({ new_line: null, old_line: 1, head_sha: sha("d") }),
      }),
      note(17, bob, "Right"),
    ],
  },
  { id: "d3", notes: [note(15, bob, "A finding", { resolvable: true })] },
  { id: "d4", notes: [note(11, ada, "A remark")] },
  { id: "d5", notes: [note(18, ada, "File", { position: position({ position_type: "file" }) })] },
];
const commits = [
  {
    id: head,
    title: "Second",
    committed_date: later,
    author_name: "Ada",
    author_email: "ada@example.test",
    stats: { additions: 4, deletions: 1 },
  },
  { id: start, title: "First", created_at: at, author_email: "bob@example.test" },
];
const diffs = [
  {
    old_path: "src/a.ts",
    new_path: "src/a.ts",
    a_mode: "100644",
    b_mode: "100644",
    diff: "@@ -1,2 +1,3 @@\n one\n-two\n+two!\n+three\n",
  },
  { old_path: "old name.ts", new_path: "new name.ts", renamed_file: true, diff: "" },
  { old_path: "big.json", new_path: "big.json", diff: "", too_large: true },
  { old_path: "gone.ts", new_path: "gone.ts", deleted_file: true, diff: "@@ -1 +0,0 @@\n-x\n" },
];
const labels = [
  { name: "bug", color: "#d9534f", description: "Broken", archived: false },
  { name: "old", color: "#cccccc", description: null, archived: true },
  { name: "area::web", color: null },
];

const wrongToken: Reply = { failureKind: "authentication" };
const missing: Reply = { failureKind: "not-found" };

const project = (fields: Json, more: Json = {}) => ({ data: { ...more, project: fields } });
const listState = {
  iid: "7",
  approved: false,
  approvedBy: { nodes: [] },
  reviewers: {
    nodes: [{ username: "bob", mergeRequestInteraction: { reviewState: "REQUESTED_CHANGES" } }],
  },
  headPipeline: { status: "FAILED" },
};
const quietState = { iid: "7", approved: null, approvedBy: null, reviewers: null };
const listNode = {
  ...listState,
  title: "Add the café page",
  webUrl: "https://gitlab.example.test/acme/web/-/merge_requests/7",
  state: "opened",
  draft: true,
  createdAt: at,
  updatedAt: later,
  mergedAt: null,
  sourceBranch: "feature",
  targetBranch: "main",
  conflicts: false,
  mergeStatusEnum: "CAN_BE_MERGED",
  author: { username: "ada", name: "Ada", avatarUrl: "/uploads/ada.png" },
  assignees: { nodes: [{ username: "bob", name: null, avatarUrl: null }] },
  labels: { nodes: [{ title: "bug", color: "#d9534f", description: null }] },
};
const award = (name: string, username: string) => ({ name, user: { username } });

const graphql = (query: string, world: Json): unknown => {
  if (query.startsWith("mutation")) {
    const errors = world.refuses === true ? ["You cannot do this"] : [];
    return { data: { payload: { errors } } };
  }
  if (query.includes("metadata { version }")) {
    return { data: { metadata: { version: world.version ?? "16.4.0" } } };
  }
  if (query.includes("stages(first: 100)")) {
    const job = (name: string, status: string, more: Json = {}) => ({
      name,
      status,
      webPath: `/acme/web/-/jobs/${name}`,
      detailedStatus: { label: status.toLowerCase() },
      ...more,
    });
    const stage = {
      name: "test",
      status: "running",
      detailedStatus: { label: "running", detailsPath: "/acme/web/-/pipelines/90#test" },
      jobs: {
        nodes: [
          job("unit", "SUCCESS"),
          job("lint", "FAILED", { allowFailure: true }),
          job("deploy", "SUCCESS", {
            downstreamPipeline: { status: "FAILED", path: "/acme/deploy/-/pipelines/4" },
          }),
        ],
        pageInfo: { hasNextPage: false },
      },
    };
    const stages = {
      nodes: world.stages === true ? [stage] : [],
      pageInfo: { hasNextPage: false },
    };
    return project({
      mergeRequest: { headPipeline: { path: "/acme/web/-/pipelines/90", stages } },
    });
  }
  if (query.includes("removeSourceBranch")) {
    return project({
      mergeRequest: {
        state: world.state ?? "merged",
        sourceBranch: "feature",
        diffHeadSha: head,
        sourceProject: { fullPath: "acme/web" },
        userPermissions: { removeSourceBranch: true },
      },
    });
  }
  if (query.includes("defaultMergeCommitMessage")) {
    const credited = "Merge it\n\nCo-authored-by: Claude <noreply@anthropic.com>";
    return project({
      mergeRequest: {
        title: "Add the café page",
        squashOnMerge: false,
        defaultMergeCommitMessage: credited,
        defaultSquashCommitMessage: credited,
      },
    });
  }
  if (query.includes("userNotesCount")) {
    if (world.gone === true) return project({ mergeRequest: null });
    return project({
      mergeRequest: {
        state: "opened",
        mergeStatusEnum: "CAN_BE_MERGED",
        detailedMergeStatus: "MERGEABLE",
        conflicts: false,
        diffHeadSha: head,
        userPermissions: { updateMergeRequest: true },
        headPipeline: {
          id: "gid://gitlab/Ci::Pipeline/90",
          status: "RUNNING",
          succeeded: { count: 3 },
          failed: { count: 0 },
          stopped: null,
          jobs: { pageInfo: { hasNextPage: false }, nodes: [] },
        },
        userNotesCount: 4,
        notes: {
          nodes: [{ lastEditedAt: later, lastEditedBy: { username: "ada" }, resolved: true }],
        },
      },
    });
  }
  if (query.includes("diffStats { path")) {
    const stats = [
      { path: "src/a.ts", additions: 2, deletions: 1 },
      { path: "gone.ts", additions: 0, deletions: 1 },
    ];
    return project({ mergeRequest: { diffStatsSummary: { fileCount: 3 }, diffStats: stats } });
  }
  if (query.includes("nodes { iid diffStatsSummary")) {
    const nodes = [{ iid: "7", diffStatsSummary: { additions: 12, deletions: 5 } }];
    return project({ mergeRequests: { nodes } });
  }
  if (query.includes("pushToSourceBranch")) {
    return project(
      {
        visibility: "public",
        mergeRequest: {
          author: { username: "ada" },
          userPermissions: { pushToSourceBranch: true },
          sourceBranchProtected: false,
          sourceProject: { visibility: "public" },
        },
      },
      { currentUser: { username: "ada" } },
    );
  }
  if (query.includes("adminMergeRequest")) {
    const nodes = [{ title: "bug", color: "#d9534f", description: "Broken" }];
    return project({
      mergeRequest: { userPermissions: { adminMergeRequest: true }, labels: { nodes } },
    });
  }
  if (query.includes("awardEmoji")) {
    return project(
      {
        mergeRequest: {
          awardEmoji: {
            nodes: [award("thumbsup", "ada"), award("tada", "bob"), award("x", "bob")],
          },
          notes: {
            pageInfo: { hasNextPage: false, endCursor: null },
            nodes: [
              {
                id: "gid://gitlab/Note/11",
                author: { username: "ada", bot: false },
                lastEditedAt: later,
                lastEditedBy: { username: "ada" },
                resolved: false,
                awardEmoji: { nodes: [award("eyes", "ada")] },
              },
              {
                id: "gid://gitlab/DiffNote/12",
                author: { username: "review-bot", bot: true },
                lastEditedAt: null,
                lastEditedBy: null,
                resolved: false,
                awardEmoji: { nodes: [] },
              },
            ],
          },
        },
      },
      { currentUser: { username: "ada" } },
    );
  }
  if (query.includes("blobs(")) {
    const nodes = [{ path: "src/a.ts", oid: sha("e") }];
    return project({ repository: { blobs: { nodes } } });
  }
  if (query.includes("pageInfo { hasNextPage endCursor }")) {
    const mergeRequests = {
      pageInfo: { hasNextPage: true, endCursor: "next1" },
      nodes: [listNode],
    };
    return project({ mergeRequests }, { metadata: { enterprise: true } });
  }
  if (query.includes("mergeRequests(iids: $iids")) {
    const nodes = [world.quiet === true ? quietState : listState];
    return project({ mergeRequests: { nodes } }, { metadata: { enterprise: true } });
  }
  throw new Error(`No made-up answer for ${query}`);
};

/** What GitLab's REST API answers `path` (without its query) with; undefined is a 404. */
const rest = (path: string, method: string, world: Json): unknown => {
  const within = path.replace(/^projects\/acme%2Fweb/u, "");
  if (path === "user") return { username: "ada" };
  if (path.endsWith("/bridges")) {
    const downstream = {
      id: 4,
      status: "failed",
      web_url: "https://gitlab.example.test/acme/deploy/-/pipelines/4",
    };
    return [{ name: "deploy", allow_failure: false, downstream_pipeline: downstream }];
  }
  if (method !== "GET") {
    return within.endsWith("cancel_merge_when_pipeline_succeeds") ? mergeRequest() : {};
  }
  if (within === "") {
    return { merge_method: "ff", squash_option: "default_on", default_branch: "main" };
  }
  if (within === "/merge_requests") return [mergeRequest(), { iid: "not a number" }];
  if (within === "/issues") return [{ iid: 3, title: "It breaks", state: "opened" }];
  if (within === "/users") return [ada, bob, bot];
  if (within === "/labels") return labels;
  if (within.startsWith("/labels/")) {
    return within === "/labels/bug" ? labels[0] : undefined;
  }
  if (within === "/merge_requests/7") return mergeRequest(world.mergeRequest as Json | undefined);
  if (within === "/merge_requests/7/notes") return notes;
  if (within === "/merge_requests/7/discussions") return discussions;
  if (within === "/merge_requests/7/commits") return commits;
  if (within === "/merge_requests/7/diffs") return world.old === true ? undefined : diffs;
  if (within === "/merge_requests/7/changes") return { changes: diffs, changes_count: "4" };
  if (within.startsWith("/merge_requests/7/") && within.endsWith("award_emoji")) {
    return [
      { id: 71, name: "thumbsup", user: ada },
      { id: 72, name: "eyes", user: bob },
    ];
  }
  if (within === `/repository/commits/${head}`) return { id: head, parent_ids: [base] };
  if (within === "/repository/branches/feature") {
    return { default: world.isDefault === true, commit: { id: head, authored_date: at } };
  }
  if (within === `/repository/commits/${head}/diff`) return diffs.slice(0, 1);
  return undefined;
};

const run = (input: SourceControlProcessInput, world: Json): Reply => {
  if (world.signedOut === true) return wrongToken;
  const [command, target = ""] = input.args;
  if (command === "mr")
    return world.refuses === true ? { failureKind: "command-failed" } : { stdout: "" };
  const path = target.replace(/\?.*$/u, "");
  if (path === "graphql") {
    const { query } = JSON.parse(input.stdin ?? "{}") as { readonly query: string };
    return { stdout: JSON.stringify(graphql(query, world)) };
  }
  if (path.endsWith("/raw_diffs")) {
    return {
      stdout:
        "diff --git a/big.json b/big.json\n--- a/big.json\n+++ b/big.json\n@@ -1 +1 @@\n-{}\n+[]\n",
    };
  }
  if (path.endsWith("/raw")) {
    if (path.includes("binary")) return { stdout: "a\0b" };
    if (path.includes("huge")) return { stdout: "cut", stdoutTruncated: true };
    return { stdout: target.endsWith(base) ? "one\ntwo\n" : "one\ntwo!\nthree\n" };
  }
  const method = input.args[input.args.indexOf("--method") + 1];
  const answer = rest(path, input.args.includes("--method") ? (method ?? "GET") : "GET", world);
  return answer === undefined ? missing : { stdout: JSON.stringify(answer) };
};

const repository = { cwd: "/work/web", repository: "acme/web", host: "gitlab.example.test" };
const step = (method: string, input: Json = {}) => ({ method, input: { ...repository, ...input } });
const seven = (method: string, input: Json = {}) => step(method, { number: 7, ...input });
const one = (name: string, asked: ForgeCase["steps"][number], world: Json = {}): ForgeCase => ({
  name,
  world,
  steps: [asked],
});
const listing = (input: Json = {}) =>
  step("listChangeRequests", {
    state: "open",
    involvement: "all",
    viewer: "ada",
    limit: 20,
    ...input,
  });
const filters = {
  draft: "hide",
  review: "changes-requested",
  labels: [["bug"], ["one", "two"]],
  excludedLabels: ["old"],
  author: "@me",
  assignee: "bob",
};
const file = (path: string, more: Json = {}) =>
  seven("getDiffFileContents", { changeType: "change", oldPath: path, newPath: path, ...more });
const action = (name: string, more: Json = {}) => seven("runAction", { action: name, ...more });
const fork = { source_project_id: 6, allow_collaboration: true };
const merged = {
  state: "merged",
  merged_at: later,
  merge_commit_sha: sha("f"),
  sha: null,
  user: { can_merge: false },
};
const added = (newLine: number) => ({ kind: "added", newLine });
const comments = [
  { path: "src/a.ts", position: added(2), body: "One line" },
  { path: "src/a.ts", startPosition: added(2), position: added(3), body: "Two lines" },
  {
    path: "new name.ts",
    oldPath: "old name.ts",
    position: { kind: "context", oldLine: 1, newLine: 1 },
    body: "Renamed",
  },
];
const review = (more: Json = {}) =>
  seven("submitReview", { verdict: "comment", body: "", comments: [], ...more });

const cases: ReadonlyArray<ForgeCase> = [
  one("the viewer", step("getViewer")),
  one("a viewer who is signed out", step("getViewer"), { signedOut: true }),
  one("a REST list", listing()),
  one("a REST list whose states say nothing", listing(), { quiet: true }),
  one("a filtered REST list", listing({ involvement: "reviewing", query: "café", filters })),
  one("a GraphQL list", listing({ limit: 1, involvement: "authored" }), { version: "18.2.1" }),
  one(
    "the next page of a filtered GraphQL list",
    listing({
      limit: 1,
      state: "merged",
      query: "café",
      filters,
      cursor: { updatedBefore: later, delivered: 1, seenAt: [7], resumeAfter: "next1" },
    }),
    { version: "17.9" },
  ),
  one("a list while signed out", listing(), { signedOut: true }),
  one(
    "line counts",
    step("listChangeRequestStats", { changeRequests: [{ repository: "acme/web", number: 7 }] }),
  ),
  one("the lines of each file", seven("getFileStats")),
  one("checks by stage", seven("getChangeRequestChecks"), { stages: true }),
  one("checks without stages", seven("getChangeRequestChecks")),
  one("a preview", seven("getChangeRequestPreview")),
  one("a summary", seven("getChangeRequestSummary")),
  one("a summary whose states say nothing", seven("getChangeRequestSummary"), { quiet: true }),
  one("a detail", seven("getChangeRequest")),
  one("a detail from a fork", seven("getChangeRequest"), { mergeRequest: fork }),
  one("a merged detail", seven("getChangeRequest"), { mergeRequest: merged }),
  one("a detail with little in it", seven("getChangeRequest"), {
    mergeRequest: {
      author: null,
      assignees: null,
      reviewers: null,
      labels: null,
      head_pipeline: null,
      diff_refs: null,
      diverged_commits_count: null,
      merge_when_pipeline_succeeds: true,
      squash_on_merge: true,
      detailed_merge_status: "need_rebase",
    },
  }),
  one("a detail while signed out", seven("getChangeRequest"), { signedOut: true }),
  one("a merge request that is not there", step("getChangeRequest", { number: 8 })),
  {
    name: "a detail that is held until a write",
    steps: [
      seven("getChangeRequest"),
      seven("getChangeRequestChecks"),
      seven("comment", { body: "Done" }),
      seven("getChangeRequestChecks"),
    ],
  },
  {
    name: "a detail that is held until it is forgotten",
    steps: [
      seven("getChangeRequestChecks"),
      step("forgetChangeRequestReads", { number: 8 }),
      seven("getChangeRequestChecks"),
      seven("forgetChangeRequestReads"),
      seven("getChangeRequestChecks"),
    ],
  },
  one("what a watch compares", seven("getChangeRequestWatchFingerprint")),
  one("a watch of nothing", seven("getChangeRequestWatchFingerprint"), { gone: true }),
  one("activity", seven("getChangeRequestActivity")),
  one("activity while signed out", seven("getChangeRequestActivity"), { signedOut: true }),
  one("permissions", seven("getViewerPermissions")),
  one("permissions once merged", seven("getViewerPermissions"), { mergeRequest: merged }),
  one("a diff", seven("getDiff")),
  one("the diff of an old GitLab", seven("getDiff"), { old: true }),
  one("the diff of a commit", seven("getDiff", { commit: head })),
  one("the second page of a diff", seven("getDiff", { cursor: "2" })),
  one("no page of a diff", seven("getDiff", { cursor: "zero" })),
  one("no commit", seven("getDiff", { commit: "main" })),
  one("a file held back from a diff", seven("getDiff", { path: "big.json" })),
  one("a file not in the diff", seven("getDiff", { path: "other.json" })),
  one("both sides of a file", file("src/a.ts")),
  one("both sides in a commit", file("src/a.ts", { commit: head })),
  one("a new file", file("src/a.ts", { changeType: "new" })),
  one("a binary file", file("binary.png")),
  one("a huge file", file("huge.json")),
  one("revisions", seven("getFileRevisions", { paths: ["src/a.ts", "gone.ts"] })),
  one("reviewers to choose", seven("listReviewerCandidates")),
  one("reviewers found", seven("listReviewerCandidates", { query: "review" })),
  one("labels to choose", seven("listLabelCandidates")),
  one("a label added", seven("setLabels", { labels: ["bug"], applied: true })),
  one("an unknown label", seven("setLabels", { labels: ["bug", "none/such"], applied: true })),
  one("labels taken off", seven("setLabels", { labels: ["bug", "x"], applied: false })),
  one("a repository's labels", step("listRepositoryLabels")),
  one("labels found", step("listRepositoryLabels", { query: "bu" })),
  one("authors", step("searchRepositoryAuthors")),
  one("authors found", step("searchRepositoryAuthors", { query: "adam" })),
  one("references", step("searchRepositoryReferences")),
  one("a numbered issue", step("searchRepositoryReferences", { query: "3", sigil: "#" })),
  one("merge requests by title", step("searchRepositoryReferences", { query: "café", sigil: "!" })),
  one(
    "a reviewer asked",
    seven("setReviewerRequest", { reviewers: [{ kind: "user", id: "3" }], requested: true }),
  ),
  one(
    "a reviewer let go",
    seven("setReviewerRequest", { reviewers: [{ kind: "user", id: "2" }], requested: false }),
  ),
  one("a merge", action("merge", { mergeMethod: "merge", expectedHeadSha: head })),
  one(
    "a squash without credits",
    action("merge", { mergeMethod: "squash", removeAgentCreditsOnMerge: true }),
  ),
  one("a merge without credits", action("merge", { removeAgentCreditsOnMerge: true })),
  one("a rebase and merge", action("merge", { mergeMethod: "rebase", expectedHeadSha: head })),
  one(
    "a rebase of another head",
    action("merge", { mergeMethod: "rebase", expectedHeadSha: base }),
  ),
  one("a refused merge", action("merge"), { refuses: true }),
  one("auto-merge", action("enable-auto-merge", { mergeMethod: "squash" })),
  one("no auto-merge", action("disable-auto-merge")),
  ...["ready", "draft", "close", "reopen", "update-branch"].map((name) => one(name, action(name))),
  one("a revert", action("revert"), { mergeRequest: merged }),
  one("a revert of an open one", action("revert")),
  one("a branch deleted", action("delete-branch"), { mergeRequest: merged }),
  one("a default branch", action("delete-branch"), { mergeRequest: merged, isDefault: true }),
  one("the branch of an open one", action("delete-branch"), { state: "opened" }),
  one("a new title", seven("updateChangeRequest", { title: "New", body: "" })),
  one("maintainer edits", seven("updateChangeRequest", { maintainerCanModify: false })),
  one("a comment", seven("comment", { body: "true" })),
  one("a comment while signed out", seven("comment", { body: "x" }), { signedOut: true }),
  one(
    "a comment changed",
    seven("updateComment", { commentId: "11", kind: "issue-comment", body: "New" }),
  ),
  one("a review of lines", review({ comments, body: "All", expectedHeadSha: head })),
  one("a review of another head", review({ comments, expectedHeadSha: base })),
  one("an approval", review({ verdict: "approve", expectedHeadSha: head })),
  one("changes asked for", review({ verdict: "request-changes", body: "No" })),
  one("changes refused", review({ verdict: "request-changes" }), { refuses: true }),
  one("a reply", seven("replyToThread", { threadId: "d1", body: "Yes" })),
  one("a thread resolved", seven("setThreadResolution", { threadId: "d1", resolved: true })),
  one("a reaction", seven("setReaction", { content: "heart", reacted: true })),
  one(
    "a reaction taken back",
    seven("setReaction", { subjectId: "11", content: "thumbs-up", reacted: false }),
  ),
];

export const gitlab: Forge = { driver, run, cases };
