import type { SourceControlProcessInput } from "@ortres/source-control-core/server/SourceControlHost";
import { driver } from "@ortres/source-control-gitcafe/server/driver";

import {
  asks,
  at,
  base,
  commonCases,
  head,
  json,
  later,
  nothing,
  older,
  one,
  sha,
  trouble,
} from "./common.ts";
import type { Forge, ForgeCase, HttpAsked, HttpReply, Json, Reply } from "./forge.ts";

const local = (handle: string, name: string | null, more: Json = {}): Json => ({
  kind: "local",
  actorId: `actor_${handle}`,
  handle,
  displayName: name,
  avatarUrl: name === null ? null : `/avatars/${handle}.png`,
  ...more,
});
const ada = local("ada", "Ada");
const bot = local("review-bot", null, { bot: true });
const bob = {
  kind: "github",
  actorId: "actor_bob",
  login: "bob",
  avatarUrl: "https://avatars.example.test/bob",
  accountType: "user",
  linkedProfile: { handle: "bobby", actorId: "actor_bobby" },
};
const gone = { kind: "unavailable", actorId: "actor_gone" };

const listed = (more: Json = {}): Json => ({
  id: "pr_7",
  number: 7,
  title: "Add the café page",
  state: "open",
  draft: false,
  sourceBranch: "feature",
  targetBranch: "main",
  headOid: head,
  author: ada,
  createdAt: at,
  updatedAt: later,
  version: 3,
  reviewers: [{ actor: bob }, { actor: gone }],
  labels: [{ name: "bug", color: "#d9534f" }],
  ...more,
});
const detail = (more: Json = {}): Json => ({
  ...listed({ reviewers: undefined, labels: undefined }),
  description: "What it does.",
  closedAt: null,
  mergedAt: null,
  sourceRepo: { owner: "ada", name: "web" },
  observedBaseOid: base,
  mergeRoute: "native",
  lockedAt: null,
  viewerActorId: "actor_ada",
  mergeResultOid: null,
  providerMerge: null,
  capabilities: { comment: true, review: true, merge: true, edit: true, moderate: false },
  ...more,
});
const may = {
  edit: true,
  hide: false,
  unhide: false,
  delete: true,
  resolve: true,
  unresolve: false,
};
const comment = (id: string, author: Json, body: string | null, more: Json = {}): Json => ({
  id,
  threadId: id,
  version: 1,
  author,
  body,
  createdAt: at,
  path: null,
  line: null,
  side: null,
  commitOid: null,
  resolvedAt: null,
  capabilities: may,
  ...more,
});
const inline = { path: "src/a.ts", line: 2, side: "right", commitOid: head };
const comments = [
  comment("13", ada, "Right", { ...inline, threadId: "12", createdAt: later }),
  comment("11", ada, "A remark"),
  comment("12", bob, "On a line", inline),
  comment("14", bot, "Before", { ...inline, side: "left", commitOid: older, resolvedAt: later }),
  comment("15", bob, null, { path: "src/a.ts" }),
];
const review = (id: string, verdict: string, author: Json, more: Json = {}) => ({
  id,
  author,
  body: null,
  verdict,
  dismissedAt: null,
  createdAt: later,
  ...more,
});
const reviews = [
  review("r1", "approve", bob, { body: "Good" }),
  review("r2", "request_changes", bot, { dismissedAt: later }),
  review("r3", "comment", ada),
];
const reaction = (kind: string, id: string, value: string, more: Json = {}) => ({
  subject: { kind, id },
  emoji: { kind: "unicode", value },
  count: 2,
  viewerReactionId: null,
  reactors: [ada, gone],
  ...more,
});
const reactions = [
  reaction("pull_request", "pr_7", "❤️"),
  reaction("pull_request_comment", "11", "👍", { viewerReactionId: "reaction_1" }),
  reaction("pull_request_comment", "11", "🦀"),
  { ...reaction("pull_request", "pr_7", "x"), emoji: { kind: "custom", id: "party" } },
];
const check = (id: string | null, name: string, conclusion: string | null, more: Json = {}) => ({
  id,
  provider: "github",
  githubApp: "actions",
  name,
  status: conclusion === null ? "in_progress" : "completed",
  conclusion,
  summary: null,
  detailsUrl: `https://github.com/acme/web/actions/runs/1/job/${id}`,
  ...more,
});
const checks = [
  check("100", "unit", "failure"),
  check("101", "unit", "success", { summary: "Passed" }),
  check("99", "unit", "cancelled"),
  check("102", "unit", "skipped", { provider: "native" }),
  check("status:lint", "lint", "neutral"),
  check(null, "deploy", null, { detailsUrl: null }),
  check("103", "approve", "action_required"),
];
const labels = [
  { id: "label_1", name: "bug", color: "#d9534f", description: "Broken" },
  { id: "label_2", name: "area/web", color: null },
  { id: "label_3", name: "old", color: "#cccccc", description: null },
];
const line = (origin: string, content: string) => ({ origin, content });
const files = [
  { path: "src/a.ts", status: "modified" },
  { path: "new name.ts", oldPath: "old name.ts", status: "renamed" },
  { path: "logo.png", status: "added", binary: true },
  { path: "big.json", status: "modified", tooLarge: true },
  { path: "gone.ts", status: "deleted" },
  { path: "module", status: "modified", isSubmodule: true, oldOid: older, newOid: head },
];
const hunks: Readonly<Record<string, Json>> = {
  "src/a.ts": {
    additions: 2,
    deletions: 1,
    hunks: [
      {
        oldStart: 1,
        oldLines: 2,
        newStart: 1,
        newLines: 3,
        lines: [line(" ", "one\n"), line("-", "two"), line("<", ""), line("+", "two!\n")].concat(
          line("+", "three"),
        ),
      },
    ],
  },
  "gone.ts": {
    additions: 0,
    deletions: 1,
    hunks: [{ oldStart: 1, oldLines: 1, newStart: 0, newLines: 0, lines: [line("-", "x\n")] }],
  },
};
const stack = {
  id: "stack_1",
  number: 4,
  revision: 9,
  landingBase: "main",
  members: [
    [8, "Then this", "open", 3],
    [7, "Add the café page", "open", 2],
    [6, "First this", "merged", 1],
  ].map(([number, title, state, position]) => ({
    pullRequestNumber: number,
    title,
    state,
    draft: number === 8,
    sourceBranch: `layer-${number}`,
    position,
  })),
};

const http = (asked: HttpAsked, world: Json): HttpReply => {
  const wrong = trouble(asked, world);
  if (wrong !== undefined) return wrong;
  const url = new URL(asked.url);
  const path = url.pathname.replace(/^\/api/u, "");
  const within = path.replace(/^\/repos\/[^/]+\/[^/]+/u, "");
  const after = url.searchParams.get("after");
  const pages = (items: ReadonlyArray<unknown>, split: number) =>
    json({
      items: after === null ? items.slice(0, split) : items.slice(split),
      next: after === null && items.length > split ? "page2" : null,
    });
  const version = { version: world.moved === true ? 4 : 3, headOid: head, comparisonBaseOid: base };
  if (path === "/auth/principal") return json({ actorId: "actor_ada", handle: "ada" });
  if (path === "/users")
    return json({ items: [{ handle: "bob", avatarUrl: "/bob.png" }], next: "more" });
  if (path.startsWith("/users/"))
    return path === "/users/ada" ? json({ actorId: "actor_ada" }) : json({ title: "Nobody" }, 404);
  if (asked.method === "GET") {
    if (within === "/pulls")
      return pages(
        [
          listed(),
          listed({ id: "pr_5", number: 5, author: bob, draft: true, headOid: null }),
          listed({ id: "pr_4", number: 4, author: gone, state: "merged", createdAt: older0 }),
        ],
        2,
      );
    if (within === "/pulls/9") {
      const location = "/api/repos/acme/web/pulls/7";
      return { status: 307, reply: "", replyHeaders: { location } };
    }
    if (within === "/pulls/7" || within === "/pulls/8")
      return json(detail(world.pull as Json | undefined));
    if (within === "/pulls/7/status")
      return json({
        merge: {
          conflicts: "none",
          fastForward: false,
          strategies: ["merge", "squash"],
          permitted: true,
          reasons: [],
          blockers: [{ blockedStrategies: ["squash"] }],
          ...(world.merge as Json | undefined),
        },
        checks: { pending: 1, failing: 0, total: 4 },
      });
    if (within === `/commits/${head}/checks`) return pages(checks, 4);
    if (within === "/pulls/7/reviewers")
      return pages(
        [
          { id: "actor_bob", actor: bob },
          { id: "actor_gone", actor: gone },
        ],
        5,
      );
    if (within === "/pulls/7/reviewer-candidates")
      return pages(
        [ada, bob, bot, gone].map((actor) => ({ id: actor.actorId, actor })),
        3,
      );
    if (within === "/pulls/7/labels") return pages(labels.slice(0, 1), 5);
    if (within === "/labels") return pages(labels, 2);
    if (within === "/pulls/7/changes") return json({ ...version, ...filesPage(after, url) });
    if (within === "/pulls/7/comments") return pages(comments, 3);
    if (within === "/pulls/7/reviews") return pages(reviews, 5);
    if (within === "/pulls/7/reactions/") return pages(reactions, 5);
    if (within === "/pulls/7/commits")
      return json({
        items: [
          { oid: older, summary: "First", time: 1_782_900_000 },
          { oid: head, summary: "Second", time: 1_782_986_400 },
        ],
        truncated: false,
        next: null,
        headOid: head,
      });
    if (within === "/pulls/7/stack") return json({ stack: world.alone === true ? null : stack });
    if (within === "/commit") return json({ oid: base });
    if (within === "/collaborators")
      return json({ items: [{ handle: "ada", displayName: "Ada", avatarUrl: null }], next: null });
    if (within === "/blob") {
      const filePath = url.searchParams.get("path");
      const text = url.searchParams.get("oid") === base ? "one\ntwo\n" : "one\ntwo!\nthree\n";
      return json({
        commit: url.searchParams.get("oid"),
        path: filePath,
        size: filePath === "huge.ts" ? 2_000_000 : text.length,
        binary: filePath === "logo.png",
        content: filePath === "empty.ts" ? null : text,
      });
    }
    if (within.startsWith("/ci/github/checks/"))
      return within === "/ci/github/checks/101/log"
        ? json({ content: "one\ntwo\nthree\n", truncated: false })
        : json({ title: "No log" }, 404);
    if (within === "/pulls/7/comments/11/detail") return json({ id: "11", version: 2 });
    return json({ title: "Nothing here" }, 404);
  }
  if (within === "/pulls/7/diff-files") {
    const { paths } = JSON.parse(asked.body) as { readonly paths: ReadonlyArray<string> };
    const items = files
      .filter((file) => paths.includes(file.path))
      .map((file) => ({ ...file, ...hunks[file.path] }));
    return json({ ...version, items });
  }
  if (within === "/pulls/7/merge")
    return json({
      id: "merge_1",
      state: world.refuses === true ? "failed" : "accepted",
      ...(world.refuses === true ? { reason: "Checks are missing." } : {}),
    });
  if (within.startsWith("/pulls/stacks/"))
    return json({ id: "op_1", state: world.refuses === true ? "stopped" : "running" });
  if (/^\/pulls\/7\/(?:ready|draft|close|reopen)$/u.test(within)) {
    if (world.silent === true) return nothing;
    const closed = within.endsWith("/close") ? { state: "closed", closedAt: later } : {};
    return json({ ...detail(), ...closed, draft: within.endsWith("/draft") });
  }
  if (within.startsWith("/actions/runs/"))
    return within.includes("actwfrun_2") ? json({ title: "Still running" }, 409) : json({});
  return json({ id: "new_1", version: 4 });
};
const older0 = "2026-06-01T10:00:00.000Z";
const filesPage = (after: string | null, url: URL) => {
  if (url.searchParams.get("limit") !== "64") return { items: files, next: null };
  return after === null
    ? { items: files.slice(0, 4), next: "file4" }
    : { items: files.slice(4), next: null };
};

const run = ({ command }: SourceControlProcessInput, world: Json): Reply => {
  if (command !== "cafe") throw new Error(`GitCafe runs no ${command}`);
  if (world.missing === true) return { missing: true };
  if (world.signedOut === true) return { exitCode: 1, stdout: "", stderr: "not signed in" };
  return { stdout: "protocol=https\nhost=git.cafe\nusername=ada\npassword=made-up\n" };
};

const at7 = { cwd: "/work/web", repository: "acme/web", host: "git.cafe" };
const { action, comments: lines, file, listing, review: reviewed, seven, step } = asks(at7);
const heads = [{ number: 7, headSha: head }];
const byActor = (requested: boolean) =>
  seven("setReviewerRequest", {
    reviewers: [{ kind: "user", id: requested ? "actor_review-bot" : "actor_bob" }],
    requested,
  });
const job = (id: number) => `https://github.com/acme/web/actions/runs/1/job/${id}`;
const ran = (id: string) => `https://git.cafe/acme/web/actions/runs/${id}`;
const cases: ReadonlyArray<ForgeCase> = [
  ...commonCases(at7, [
    "getChangeRequestStack",
    "getChangeRequestPreview",
    "getChangeRequestSummary",
    "getDiffFilePaths",
    "getDiffFileContents",
    "listLabelCandidates",
    "setLabels",
    "listRepositoryLabels",
    "searchRepositoryAuthors",
    "updateComment",
  ]),
  one("a viewer without a host", { method: "getViewer", input: { cwd: "/work/web" } }),
  one("my own as another viewer", listing({ involvement: "authored", viewer: "eve" })),
  one("the rest of a list", listing({ cursor: { delivered: 1, resumeAfter: `${at}~7` } })),
  one("an unknown author", listing({ filters: { author: "eve" } })),
  one("a reader's own without a principal", listing({ involvement: "authored" }), {
    status: 500,
    only: "/auth/principal",
  }),
  one("a host that is not GitCafe", step("listChangeRequests", { host: "git.example.test" })),
  one("a renumbered pull request", step("getChangeRequestPreview", { number: 9 })),
  one("a merged detail", seven("getChangeRequest"), {
    pull: { state: "merged", mergedAt: later, mergeResultOid: sha("f") },
  }),
  one("a detail that GitHub has merged", seven("getChangeRequest"), {
    pull: { providerMerge: { mergedAt: later, mergeCommitOid: sha("f") } },
  }),
  one("a detail that is being merged", seven("getChangeRequest"), {
    merge: { reasons: ["provider-merge-pending"], conflicts: "pending", fastForward: null },
  }),
  one("a detail in conflict", seven("getChangeRequest"), {
    merge: { permitted: false, conflicts: "conflicting", fastForward: true },
  }),
  one("a detail without a head", seven("getChangeRequest"), {
    pull: { headOid: null, sourceRepo: null, description: null, author: gone },
  }),
  one("a detail whose reviewers are withheld", seven("getChangeRequest"), {
    status: 403,
    only: "/reviewers",
  }),
  one("a detail of another author", seven("getChangeRequest"), {
    pull: { author: bob, draft: true, lockedAt: later, viewerActorId: "actor_bobby" },
  }),
  one("a summary without lines", seven("getChangeRequestSummary"), {
    status: 500,
    only: "/diff-files",
  }),
  one("activity without commits", seven("getChangeRequestActivity"), {
    status: 404,
    only: "/commits",
  }),
  one("activity without reactions", seven("getChangeRequestActivity"), {
    garbage: true,
    only: "/reactions/",
  }),
  one("no stack", seven("getChangeRequestStack"), { alone: true }),
  one(
    "the second page of a diff",
    seven("getDiff", {
      cursor: JSON.stringify({ version: 3, headOid: head, baseOid: base, after: "file4" }),
    }),
  ),
  one(
    "a page of an older diff",
    seven("getDiff", {
      cursor: JSON.stringify({ version: 2, headOid: older, baseOid: base, after: "file4" }),
    }),
  ),
  one("a diff from an odd place", seven("getDiff", { cursor: "zero" })),
  one("a diff that has moved", seven("getDiff"), { moved: true }),
  one("a binary file", file("logo.png")),
  one("a huge file", file("huge.ts")),
  one("a file without text", file("empty.ts")),
  one("a file over the server's limit", file("src/a.ts"), { status: 413, only: "/blob" }),
  one(
    "logs",
    seven("getCheckLogs", {
      tailLines: 2,
      checks: [
        { name: "unit", url: job(101) },
        { name: "lint", url: job(102) },
        { name: "other", url: "https://ci.example.test/1" },
        { name: "none", url: null },
      ],
    }),
  ),
  one(
    "checks run again",
    seven("rerunChecks", {
      checks: [
        { name: "unit", url: ran("actwfrun_1") },
        { name: "lint", url: ran("actwfrun_1") },
        { name: "deploy", url: ran("actwfrun_2") },
        { name: "mirror", url: job(101) },
        { name: "none", url: null },
      ],
    }),
  ),
  one("a merge through GitHub", action("merge"), { pull: { mergeRoute: "provider" } }),
  one("a merge without a route", action("merge"), { pull: { mergeRoute: "unsupported" } }),
  one("a merge of a merged one", action("merge"), { pull: { state: "merged" } }),
  one("a refused merge", action("merge"), { refuses: true }),
  one(
    "a stack landed",
    action("merge", { mergeMethod: "squash", stackNumber: 4, expectedStackHeads: heads }),
  ),
  one("a stack that has moved", action("merge", { stackNumber: 4, expectedStackHeads: [] })),
  one(
    "a stack put on its base",
    action("update-branch", {
      stackNumber: 4,
      expectedStackHeads: [...heads, { number: 8, headSha: head }],
    }),
  ),
  one("a stack that stops", action("merge", { stackNumber: 4, expectedStackHeads: heads }), {
    refuses: true,
  }),
  one("a stack closed", action("close", { stackNumber: 4 })),
  one("an action that answers nothing", action("close"), { silent: true }),
  one("a review of an unknown head", reviewed({ verdict: "approve" }), { pull: { headOid: null } }),
  one("one line", reviewed({ comments: lines.slice(0, 1) })),
  one("a reviewer added", byActor(true)),
  one("a reviewer taken off", byActor(false)),
  one("a reviewer without the scopes", byActor(true), { status: 403, only: "/reviewers" }),
  one(
    "a reaction that is there already",
    seven("setReaction", {
      subjectId: "11",
      content: "thumbs-up",
      reacted: true,
    }),
  ),
  one("a detail without the CLI", seven("getChangeRequest"), { missing: true }),
  one("a detail while signed out", seven("getChangeRequest"), { signedOut: true }),
  one("a detail with a refused token", seven("getChangeRequest"), { status: 401 }),
  one("a detail that is forbidden", seven("getChangeRequest"), { status: 403 }),
  one("a detail that is not there", seven("getChangeRequest"), { status: 404 }),
  one("a detail over the limit", seven("getChangeRequest"), { status: 429 }),
  one("a detail that is no JSON", seven("getChangeRequest"), { garbage: true }),
  {
    name: "what is held between reads",
    steps: [
      listing(),
      listing({ filters: { author: "bob" } }),
      seven("getChangeRequestSummary"),
      seven("getChangeRequestSummary"),
    ],
  },
];

export const gitcafe: Forge = {
  driver,
  run,
  http,
  stable: (text) =>
    text.replaceAll(
      /[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}/gu,
      "<id>",
    ),
  cases,
};
