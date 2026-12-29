import type { SourceControlProcessInput } from "@ortres/source-control-core/server/SourceControlHost";
import { driver } from "@ortres/source-control-tanstack-source/server/driver";

import {
  asks,
  base,
  commonCases,
  head,
  json,
  nothing,
  older,
  one,
  patch,
  sha,
  trouble,
} from "./common.ts";
import type { Forge, ForgeCase, HttpAsked, HttpReply, Json, Reply } from "./forge.ts";

const first = Date.UTC(2026, 6, 1, 10);
const second = Date.UTC(2026, 6, 2, 10);

const listed = (more: Json = {}): Json => ({
  number: 7,
  title: "Add the café page",
  state: "open",
  draft: false,
  author: "ada",
  labels: ["bug"],
  head: "refs/heads/feature",
  createdAt: second,
  visibility: "public",
  ...more,
});
const rows: Readonly<Record<number, Json>> = {
  7: listed(),
  6: listed({ number: 6, author: "deps[bot]", head: "bob:topic", createdAt: first, draft: true }),
  5: listed({ number: 5, state: "merged", createdAt: second - 1, visibility: "private" }),
  4: listed({ number: 4, state: "closed", author: null, createdAt: first }),
};
const detail = (number: number, more: Json = {}): Json => ({
  ...rows[number],
  body: "What it does.",
  base: "main",
  headRepo: "ada/web",
  headSha: head,
  baseSha: base,
  mergeCommitSha: null,
  mergedAt: number === 5 ? second : null,
  mergedBy: number === 5 ? "bob" : null,
  mergeable: true,
  changedFiles: 3,
  reviewRequests: ["bob"],
  autoMerge: null,
  locked: false,
  ...more,
});
const details = { baseSha: base, headSha: head, mergeBaseSha: base, available: true };

const runs = {
  first: "0f8fad5b-d9cb-469f-a165-70867728950e",
  second: "7c9e6679-7425-40de-944b-e07fc1f90ae7",
};
const ciRun = (id: string, headSha: string) => ({
  id,
  workflow: "ci",
  headSha,
  createdAt: first,
  htmlUrl: `https://source.tanstack.com/@acme/web/ci/${id}`,
});
const checkRun = (name: string, conclusion: string | null, more: Json = {}): Json => ({
  name,
  status: conclusion === null ? "in_progress" : "completed",
  conclusion,
  startedAt: first,
  ...more,
});
const checkRuns = [
  checkRun("unit", "failure", { jobId: "job-1" }),
  checkRun("unit", "success", { jobId: "job-2", startedAt: second, summary: "## Passed\nall" }),
  checkRun("lint", "stale", { url: "https://ci.example.test/lint" }),
  checkRun("deploy", null, { status: "waiting" }),
  checkRun("slow", null),
  checkRun("old", "failure", { view: "superseded" }),
  checkRun("odd", "timed_out"),
];
const files = [
  { path: "src/a.ts", status: "modified", additions: 2, deletions: 1 },
  { path: "gone.ts", status: "deleted", additions: 0, deletions: 1 },
  { path: "new name.ts", oldPath: "old name.ts", status: "renamed" },
];
const entry = (id: number, author: string | null, comment: string | null, more: Json = {}) => ({
  id,
  comment,
  author,
  at: first,
  updatedAt: first,
  ...more,
});
const timeline = [
  entry(11, "ada", "A remark", { updatedAt: second }),
  { event: "head_updated" },
  entry(12, "bob", "On a line", { path: "src/a.ts" }),
  entry(13, "bob", null, { review: "changes_requested" }),
  entry(14, "eve", "Hidden", { moderation: "hidden" }),
  entry(15, null, "Odd", { review: "pondered" }),
];
const threads = [
  {
    id: 12,
    path: "src/a.ts",
    side: "new",
    line: 2,
    outdated: false,
    resolved: false,
    comments: [entry(12, "bob", "On a line"), entry(16, "ada", "Right", { updatedAt: second })],
  },
  {
    id: 17,
    path: "src/a.ts",
    side: "old",
    line: null,
    outdated: true,
    resolved: true,
    comments: [entry(17, "ada", null)],
  },
  { id: 18, path: "a.ts", side: "new", line: 1, outdated: false, resolved: false, comments: [] },
];
const member = (number: number, baseRef: string) => ({
  number,
  title: `Layer ${number}`,
  headRef: `refs/heads/layer-${number}`,
  baseRef,
  draft: number === 7,
});

const http = (asked: HttpAsked, world: Json): HttpReply => {
  const wrong = trouble(asked, world);
  if (wrong !== undefined) return wrong;
  const url = new URL(asked.url);
  const path = url.pathname.replace(/^\/api\/v1/u, "");
  const within = path.replace(/^\/repos\/[^/]+\/[^/]+/u, "");
  const cursor = url.searchParams.get("cursor");
  if (path === "/user") return json({ username: "ada" });
  if (asked.method !== "GET")
    return within.endsWith(`${runs.second}/rerun`)
      ? json({ error: "Still running" }, 409)
      : nothing;
  if (within === "/pulls") {
    if (url.searchParams.get("query") === "none") return json({ items: [], next: null });
    if (url.searchParams.get("state") === "closed")
      return json({ items: [rows[5], rows[4]], next: null });
    return cursor === null
      ? json({ items: [rows[7]], next: "page/2" })
      : json({ items: [rows[6]], next: null });
  }
  const pull = /^\/pulls\/(\d+)$/u.exec(within)?.[1];
  if (pull !== undefined && rows[Number(pull)] !== undefined)
    return json(detail(Number(pull), world.pull as Json | undefined));
  if (within === "/pulls/9") {
    const location = "https://source.tanstack.com/api/v1/repos/acme/web/pulls/7";
    return { status: 301, reply: "", replyHeaders: { location } };
  }
  switch (within) {
    case "/check-runs":
      return json(checkRuns);
    case "/ci/runs":
      return cursor === null
        ? json({ items: [ciRun(runs.second, head)], next: "page2" })
        : json({ items: [ciRun(runs.first, head), ciRun(runs.first, older)], next: "page3" });
    case `/ci/runs/${runs.first}`:
      return json({ id: runs.first, jobs: [{ key: "unit", name: "unit", jobId: "job-1" }] });
    case `/ci/runs/${runs.second}`:
      return json({
        id: runs.second,
        jobs: [
          { key: "unit", name: "unit", jobId: "job-2" },
          { key: "later", name: "later", jobId: null },
        ],
      });
    case `/ci/runs/${runs.first}/jobs/unit/logs`: {
      const from = Number(url.searchParams.get("from"));
      const to = Number(url.searchParams.get("to"));
      const all = ["one", "\u001b[31mtwo\u001b[0m", "three", "four"];
      return {
        status: 200,
        reply: all.slice(from - 1, to).join("\n"),
        replyHeaders: { "x-log-steps": JSON.stringify([{ lines: 1 }, { lines: 3 }]) },
      };
    }
    case "/pulls/7/checks":
      return json({
        headSha: head,
        checks: [{ name: "ci/unit", state: "success" }],
        upToDate: world.behind !== true,
        mayMerge: world.behind !== true,
      });
    case "/pulls/7/files":
      return json({ ...details, truncated: false, files });
    case "/pulls/7/diff":
      return json({
        ...details,
        available: world.noDiff !== true,
        truncated: false,
        patch,
      });
    case "/pulls/7/stack":
      return json({
        members: world.alone === true ? [member(7, "main")] : [member(6, "main"), member(7, "x")],
      });
    case "/issues/7":
      return json({ timeline, next: world.long === true ? "page2" : null });
    case "/pulls/7/comments":
      return json(threads);
    case "/pulls/7/commits":
      return json({
        ...details,
        commitsTruncated: false,
        commits: [
          { sha: older, title: "First", author: { name: "Ada", timestamp: 1_782_900_000 } },
        ],
      });
    case "/labels":
      return json([
        { name: "bug", color: "#d9534f", description: "Broken" },
        { name: "area/web", color: null },
      ]);
    default:
  }
  if (within.startsWith("/contents/"))
    return json({
      binary: within.endsWith("logo.png"),
      truncated: false,
      content: url.searchParams.get("ref") === base ? "one\ntwo\n" : "one\ntwo!\nthree\n",
    });
  return json({ error: "Nothing here" }, 404);
};

const run = ({ command }: SourceControlProcessInput, world: Json): Reply => {
  if (command !== "src") throw new Error(`TanStack Source runs no ${command}`);
  if (world.missing === true) return { missing: true };
  if (world.signedOut === true) return { exitCode: 1, stdout: "", stderr: "no oauth token found" };
  return { stdout: "made-up\n" };
};

const at7 = { cwd: "/work/web", repository: "acme/web", host: "source.tanstack.com" };
const { action, comments, file, listing, review, seven, step } = asks(at7);
const job = (id: string, key: string) =>
  `https://source.tanstack.com/@acme/web/ci/${id}?job=${key}`;
const checks = [
  { name: "ci/unit", url: job(runs.first, "unit") },
  { name: "ci/lint", url: job(runs.second, "lint") },
  { name: "lint", url: "https://ci.example.test/lint" },
  { name: "none", url: null },
];
const mine = { reviewers: [{ kind: "user", id: "eve" }], requested: true };
const cases: ReadonlyArray<ForgeCase> = [
  ...commonCases(
    at7,
    [
      "getChangeRequestStack",
      "getChangeRequestSummary",
      "getChangeRequestChecks",
      "getDiffFilePaths",
      "getDiffFileContents",
      "getFileStats",
      "listLabelCandidates",
      "setLabels",
      "listRepositoryLabels",
      "searchRepositoryAuthors",
      "updateComment",
    ].filter((name) => name !== "searchRepositoryAuthors"),
  ),
  one("one label", listing({ filters: { labels: [["bug"]] } })),
  one(
    "the rest of a list",
    listing({
      state: "all",
      limit: 2,
      cursor: { delivered: 2, resumeAfter: `${second - 1}.5~open:pcGFnZS8y~closed:0` },
    }),
  ),
  one("two of a list", listing({ state: "all", limit: 2 })),
  one("a list from an odd place", listing({ cursor: { delivered: 2, resumeAfter: "odd" } })),
  one("an empty list", listing({ query: "none" })),
  one(
    "a repository with its mark",
    step("listChangeRequests", { ...listing().input, repository: "@acme/web" }),
  ),
  one("a host that is not Source", step("listChangeRequests", { host: "git.example.test" })),
  one("a pull request that has moved", step("getChangeRequestSummary", { number: 9 })),
  one("a merged detail", seven("getChangeRequest"), {
    pull: { state: "merged", mergedAt: second, mergedBy: "bob", mergeCommitSha: sha("f") },
  }),
  one("a closed detail", seven("getChangeRequest"), { pull: { state: "closed" } }),
  one("a draft that merges itself", seven("getChangeRequest"), {
    pull: { draft: true, autoMerge: { method: "squash" }, mergeable: false, author: "bob" },
  }),
  one("a detail with little in it", seven("getChangeRequest"), {
    pull: {
      body: null,
      author: null,
      headRepo: null,
      headSha: null,
      mergeable: null,
      changedFiles: null,
      labels: undefined,
      reviewRequests: undefined,
      autoMerge: undefined,
    },
  }),
  one("a detail that may not merge", seven("getChangeRequest"), { behind: true, alone: true }),
  one("a detail whose runs fail", seven("getChangeRequest"), { status: 500, only: "/ci/runs" }),
  one("a detail whose checks fail", seven("getChangeRequest"), {
    status: 500,
    only: "/check-runs",
  }),
  one("a detail whose files fail", seven("getChangeRequest"), { garbage: true, only: "/files" }),
  one("a summary whose checks fail", seven("getChangeRequestSummary"), {
    status: 500,
    only: "/check-runs",
  }),
  one("no stack", seven("getChangeRequestStack"), { alone: true }),
  one("more activity than a page", seven("getChangeRequestActivity"), { long: true }),
  one("activity without commits", seven("getChangeRequestActivity"), {
    status: 500,
    only: "/commits",
  }),
  one("a file of a diff", seven("getDiff", { path: "gone.ts" })),
  one("a file not in the diff", seven("getDiff", { path: "other.ts" })),
  one("no diff yet", seven("getDiff"), { noDiff: true }),
  one("a binary file", file("logo.png")),
  one("logs", seven("getCheckLogs", { checks, tailLines: 2 })),
  one("logs with a refused token", seven("getCheckLogs", { checks, tailLines: 2 }), {
    status: 401,
    only: "/logs",
  }),
  one("checks run again", seven("rerunChecks", { checks })),
  one("a merge without a head", action("merge"), { pull: { headSha: null } }),
  one("a merge of a merged one", action("merge"), { pull: { state: "merged" } }),
  one("a revert", action("revert")),
  one("a review of an unknown head", review({ comments }), { pull: { headSha: null } }),
  one("a reviewer added", seven("setReviewerRequest", mine)),
  one("a reply to an odd thread", seven("replyToThread", { threadId: "x", body: "Yes" })),
  one("an odd thread resolved", seven("setThreadResolution", { threadId: "x", resolved: true })),
  one("a detail without the CLI", seven("getChangeRequest"), { missing: true }),
  one("a detail while signed out", seven("getChangeRequest"), { signedOut: true }),
  one("a detail with a refused token", seven("getChangeRequest"), { status: 401 }),
  one("a detail that is forbidden", seven("getChangeRequest"), { status: 403 }),
  one("a detail that is not there", seven("getChangeRequest"), { status: 404 }),
  one("a detail over the limit", seven("getChangeRequest"), { status: 429 }),
  one("a detail that is no JSON", seven("getChangeRequest"), { garbage: true }),
];

export const tanstackSource: Forge = { driver, run, http, cases };
