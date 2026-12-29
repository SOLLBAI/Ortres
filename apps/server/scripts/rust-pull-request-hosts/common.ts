import type { ForgeCase, HttpAsked, HttpReply, Json } from "./forge.ts";

export const sha = (digit: string) => digit.repeat(40);
export const base = sha("a");
export const head = sha("b");
export const older = sha("c");
export const at = "2026-07-01T10:00:00.000Z";
export const later = "2026-07-02T10:00:00.000Z";
/** Far enough away that the time of a retry is the same in every recording. */
const nextCentury = "Fri, 01 Jan 2100 00:00:00 GMT";

export const patch = [
  "diff --git a/src/a.ts b/src/a.ts",
  "index 1111111..2222222 100644",
  "--- a/src/a.ts",
  "+++ b/src/a.ts",
  "@@ -1,2 +1,3 @@",
  " one",
  "-two",
  "+two!",
  "+three",
  "diff --git a/gone.ts b/gone.ts",
  "deleted file mode 100644",
  "index 3333333..0000000",
  "--- a/gone.ts",
  "+++ /dev/null",
  "@@ -1 +0,0 @@",
  "-x",
  "",
].join("\n");

export const json = (
  value: unknown,
  status = 200,
  replyHeaders: Readonly<Record<string, string>> = {},
): HttpReply => ({
  status,
  reply: JSON.stringify(value),
  replyHeaders: { "content-type": "application/json", ...replyHeaders },
});
export const nothing: HttpReply = { status: 204, reply: "" };

/**
 * What goes wrong in a case: `{ status, only }` answers every request whose method and URL hold
 * `only` with that status, and `{ garbage, only }` with something that is no JSON.
 */
export const trouble = (asked: HttpAsked, world: Json): HttpReply | undefined => {
  if (typeof world.only === "string" && !`${asked.method} ${asked.url}`.includes(world.only))
    return undefined;
  if (world.garbage === true) return { status: 200, reply: "<html>not what was asked for</html>" };
  if (typeof world.status !== "number") return undefined;
  return json(
    { message: `Made-up ${world.status}`, detail: `Made-up ${world.status}` },
    world.status,
    world.status === 429 ? { "retry-after": nextCentury } : {},
  );
};

const added = (newLine: number) => ({ kind: "added", newLine });
const comments = [
  { path: "src/a.ts", position: added(2), body: "One line" },
  { path: "src/a.ts", startPosition: added(2), position: added(3), body: "Two lines" },
  { path: "gone.ts", position: { kind: "deleted", oldLine: 1 }, body: "Why?" },
  {
    path: "new name.ts",
    oldPath: "old name.ts",
    position: { kind: "context", side: "left", oldLine: 1, newLine: 4 },
    body: "Before",
  },
  {
    path: "new name.ts",
    oldPath: "old name.ts",
    position: { kind: "context", side: "right", oldLine: 1, newLine: 4 },
    body: "After",
  },
];

type Step = ForgeCase["steps"][number];

/** The calls that every forge is asked, for one repository and its pull request 7. */
export const asks = (repository: Json) => {
  const step = (method: string, input: Json = {}): Step => ({
    method,
    input: { ...repository, ...input },
  });
  const seven = (method: string, input: Json = {}) => step(method, { number: 7, ...input });
  const listing = (input: Json = {}) =>
    step("listChangeRequests", {
      state: "open",
      involvement: "all",
      viewer: "ada",
      limit: 20,
      ...input,
    });
  const file = (path: string, more: Json = {}) =>
    seven("getDiffFileContents", { changeType: "change", oldPath: path, newPath: path, ...more });
  const action = (name: string, more: Json = {}) => seven("runAction", { action: name, ...more });
  const review = (more: Json = {}) =>
    seven("submitReview", { verdict: "comment", body: "", comments: [], ...more });
  return { step, seven, listing, file, action, review, comments };
};

export const one = (name: string, step: Step, world: Json = {}): ForgeCase => ({
  name,
  world,
  steps: [step],
});

/** The same questions to every forge; `has` names the methods that the interface leaves optional. */
export const commonCases = (
  repository: Json,
  has: ReadonlyArray<string>,
): ReadonlyArray<ForgeCase> => {
  const { step, seven, listing, file, action, review } = asks(repository);
  const filters = {
    draft: "hide",
    review: "changes-requested",
    labels: [["Bug"], ["one", "two"]],
    excludedLabels: ["old"],
    author: "@me",
    assignee: "bob",
  };
  const reviewers = [{ kind: "user", id: "bob" }];
  const all = [
    one("the viewer", step("getViewer")),
    ...["open", "closed", "merged", "all"].map((state) => one(`${state} ones`, listing({ state }))),
    one("a list of one", listing({ limit: 1 })),
    one("my own", listing({ involvement: "authored" })),
    one("those that wait for me", listing({ involvement: "reviewing" })),
    one("a filtered list", listing({ query: ' the "café" ', filters })),
    one("only drafts of another author", listing({ filters: { draft: "only", author: "bob" } })),
    one("a preview", seven("getChangeRequestPreview")),
    one("a summary", seven("getChangeRequestSummary")),
    one("checks", seven("getChangeRequestChecks")),
    one("a detail", seven("getChangeRequest")),
    one("a stack", seven("getChangeRequestStack")),
    one("activity", seven("getChangeRequestActivity")),
    one("permissions", seven("getViewerPermissions")),
    one("a diff", seven("getDiff")),
    one("the diff of a commit", seven("getDiff", { commit: head })),
    one("the diff of no commit", seven("getDiff", { commit: "main" })),
    one("the paths of a diff", seven("getDiffFilePaths")),
    one("the lines of each file", seven("getFileStats")),
    one("both sides of a file", file("src/a.ts")),
    one("both sides in a commit", file("src/a.ts", { commit: head })),
    one("a new file", file("src/a.ts", { changeType: "new" })),
    one("a deleted file", file("gone.ts", { changeType: "deleted" })),
    one("a name with odd characters", file("docs/a b#c?.md")),
    one("revisions", seven("getFileRevisions", { paths: ["src/a.ts", "gone.ts", "other.ts"] })),
    one("no revisions", seven("getFileRevisions", { paths: [] })),
    one("reviewers to choose", seven("listReviewerCandidates")),
    one("a reviewer asked", seven("setReviewerRequest", { reviewers, requested: true })),
    one("a reviewer let go", seven("setReviewerRequest", { reviewers, requested: false })),
    one("labels to choose", seven("listLabelCandidates")),
    one("labels added", seven("setLabels", { labels: ["bug", "area/web"], applied: true })),
    one("labels taken off", seven("setLabels", { labels: ["bug", "area/web"], applied: false })),
    one("an unknown label", seven("setLabels", { labels: ["none"], applied: true })),
    one("a repository's labels", step("listRepositoryLabels")),
    one("authors", step("searchRepositoryAuthors")),
    one("authors found", step("searchRepositoryAuthors", { query: "bob & co" })),
    one("a merge", action("merge", { mergeMethod: "merge", expectedHeadSha: head })),
    one("a squash", action("merge", { mergeMethod: "squash" })),
    one("a merge of no kind", action("merge")),
    ...["ready", "draft", "close", "reopen", "enable-auto-merge", "disable-auto-merge"].map(
      (name) => one(name, action(name)),
    ),
    one("auto-merge by squash", action("enable-auto-merge", { mergeMethod: "squash" })),
    one("update-branch", action("update-branch")),
    one("a rebase", action("update-branch", { updateMethod: "rebase", expectedHeadSha: head })),
    one("a new title", seven("updateChangeRequest", { title: "@New" })),
    one("a new text", seven("updateChangeRequest", { title: "New", body: "" })),
    one("a comment", seven("comment", { body: "Seen ✓" })),
    one("a comment changed", seven("updateComment", { commentId: "11", body: "New" })),
    one("a comment with an odd id", seven("updateComment", { commentId: "a/b", body: "New" })),
    one("a review without lines", review({ body: "All" })),
    one("a review of lines", review({ comments: asks(repository).comments, body: "All" })),
    one("an approval", review({ verdict: "approve", expectedHeadSha: head })),
    one("changes asked for", review({ verdict: "request-changes", body: "No" })),
    one("a reply", seven("replyToThread", { threadId: "12", body: "Yes" })),
    one("a thread resolved", seven("setThreadResolution", { threadId: "12", resolved: true })),
    one("a thread reopened", seven("setThreadResolution", { threadId: "12", resolved: false })),
    one("a reaction", seven("setReaction", { content: "heart", reacted: true })),
    one(
      "a reaction to a comment",
      seven("setReaction", { subjectId: "11", content: "eyes", reacted: true }),
    ),
    one(
      "a reaction taken back",
      seven("setReaction", { subjectId: "11", content: "thumbs-up", reacted: false }),
    ),
  ];
  const optional = new Set([
    "getChangeRequestStack",
    "getChangeRequestPreview",
    "getChangeRequestSummary",
    "getChangeRequestChecks",
    "getDiffFilePaths",
    "getDiffFileContents",
    "getFileStats",
    "getFileRevisions",
    "listLabelCandidates",
    "setLabels",
    "listRepositoryLabels",
    "searchRepositoryAuthors",
    "updateComment",
  ]);
  return all.filter(({ steps }) =>
    steps.every(({ method }) => !optional.has(method) || has.includes(method)),
  );
};
