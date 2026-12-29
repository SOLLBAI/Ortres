import type { SourceControlProcessInput } from "@ortres/source-control-core/server/SourceControlHost";
import { driver } from "@ortres/source-control-cursor-origin/server/driver";
import * as Hash from "effect/Hash";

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

const ada = { user: { id: "u1", email: "ada@example.test", displayName: "Ada", handle: "ada" } };
const bob = { user: { id: "u2", email: "bob@example.test" } };
const app = { app: { id: "a1", displayName: "Review app" } };

const pull = (more: Json = {}): Json => ({
  number: "7",
  state: "open",
  draft: false,
  merged: false,
  title: "Add the café page",
  body: "What it does.",
  head: { ref: "feature", sha: head },
  base: { ref: "main", sha: base },
  author: ada,
  createdAt: at,
  updatedAt: later,
  closedAt: null,
  mergedAt: null,
  additions: "4",
  deletions: 1,
  changedFiles: "3",
  labels: [{ name: "bug", color: "#d9534f", description: "Broken" }, { name: "plain" }],
  webUrl: "https://cursor.com/codebase/acme/web/pull/7",
  stack: null,
  version: {
    headSha: head,
    baseSha: base,
    potentialMergeCommit: { state: "prepared", baseSha: base },
  },
  ...more,
});
const thread = (id: string, more: Json = {}): Json => ({
  id,
  version: { headSha: head },
  path: "src/a.ts",
  side: "right",
  startLine: "1",
  endLine: "2",
  resolvedAt: null,
  ...more,
});
const said = (id: string, author: Json | null, body: string, more: Json = {}): Json => ({
  id,
  body,
  author,
  createdAt: at,
  updatedAt: at,
  ...more,
});
const comments = [
  said("c1", ada, "A remark", { updatedAt: later }),
  said("c2", bob, "On a line", { thread: thread("t1") }),
  said("c3", app, "Right", { thread: thread("t1"), createdAt: later }),
  said("c4", null, "Before", {
    thread: thread("t2", {
      side: "left",
      endLine: 0,
      resolvedAt: later,
      version: { headSha: older },
    }),
  }),
];
const reviews = [
  { id: "r1", author: bob, verdict: "approve", body: "Good", submittedAt: later },
  { id: "r2", author: app, verdict: "request_changes", submittedAt: at },
  { id: "r3", author: bob, verdict: "approve", submittedAt: at, dismissal: { dismissedAt: later } },
  { id: "r4", author: ada, verdict: "comment", body: null, submittedAt: at },
];
const commits = [
  {
    sha: older,
    commit: { message: "First\n\nWhy", committer: { date: at }, author: { date: later } },
    stats: { additions: "3", deletions: 0 },
  },
  { sha: head, commit: { message: "Second", author: { date: later } } },
  { sha: base, commit: { message: "No date" } },
];
const files = [
  { filename: "src/a.ts", status: "modified", patch: "@@ -1,2 +1,2 @@\n one\n-two\n+two!" },
  { filename: "gone.ts", status: "removed", patch: "@@ -1 +0,0 @@\n-x\n" },
  { filename: "new name.ts", previousFilename: "old name.ts", status: "renamed", changes: "0" },
  { filename: "twin.ts", previousFilename: "src/a.ts", status: "copied", changes: 2 },
  { filename: "logo.png", status: "added" },
];
const check = (name: string, status: string, conclusion: string | null, more: Json = {}) => ({
  name,
  status,
  conclusion,
  ...more,
});
const checks = [
  check("unit", "completed", "success", {
    detailsUrl: "https://ci.example.test/1",
    output: { title: "Passed" },
  }),
  check("lint", "completed", "timed_out"),
  check("docs", "completed", "stale"),
  check("deploy", "completed", "action_required"),
  check("slow", "in_progress", null),
  check("early", "failing", null),
];

const http = (asked: HttpAsked, world: Json): HttpReply => {
  const url = new URL(asked.url);
  if (url.pathname === "/") return { status: 200, reply: "ok" };
  const wrong = trouble(asked, world);
  if (wrong !== undefined) return wrong;
  const within = url.pathname.replace("/v1/origin/repos/acme/web", "");
  const token = url.searchParams.get("pageToken");
  const pages = (key: string, items: ReadonlyArray<unknown>, split: number) =>
    json({
      [key]: token === null ? items.slice(0, split) : items.slice(split),
      nextPageToken:
        world.circles === true || (token === null && items.length > split) ? "page2" : "",
    });
  if (asked.method !== "GET") return world.silent === true ? nothing : json({ odd: true });
  if (within === "")
    return json({ name: "web", allowMergeCommit: true, allowSquashMerge: world.squash !== false });
  if (within === "/pulls")
    return pages(
      "pullRequests",
      [
        pull(),
        pull({ number: 5, author: app, state: "merged", mergedAt: later, updatedAt: null }),
        pull({ number: 4, author: null, state: "closed", closedAt: later, draft: true }),
      ],
      2,
    );
  if (within === "/pulls/7") return json(pull(world.pull as Json | undefined));
  if (within === "/pulls/6")
    return json(pull({ number: 6, state: world.parentMerged === true ? "merged" : "open" }));
  if (within === "/pulls/7/files") return pages("files", files, 3);
  if (within === `/commits/${head}/files`) return pages("files", files.slice(0, 1), 3);
  if (within === "/pulls/7/comments") return pages("comments", comments, 3);
  if (within === "/pulls/7/reviews") return pages("reviews", reviews, 10);
  if (within === "/pulls/7/commits") return pages("commits", commits, 10);
  if (within === `/commits/${head}/check-runs`)
    return pages("checkRuns", world.green === true ? checks.slice(0, 1) : checks, 4);
  if (within === "/git/ref/heads%2Fmain")
    return json({ object: { sha: world.baseMoved === true ? sha("d") : base } });
  if (within === "/pulls/7/mergeability")
    return json({
      verdict: world.conflict === true ? "blocked" : "mergeable",
      headSha: head,
      blockers: world.conflict === true ? [{ kind: "merge_conflict" }] : [],
    });
  return json({ error: { message: "Nothing here" } }, 404);
};

const run = ({ command, args }: SourceControlProcessInput, world: Json): Reply => {
  if (command !== "origin") throw new Error(`Cursor Origin runs no ${command}`);
  if (world.missing === true) return { missing: true };
  const asked = args.join(" ");
  if (asked === "auth status --json")
    return {
      stdout: JSON.stringify({
        authenticated: world.signedOut !== true,
        account: world.signedOut === true ? null : { email: "ada@example.test" },
      }),
    };
  if (asked === "auth token")
    return world.signedOut === true
      ? { exitCode: 1, stdout: "", stderr: "Error: not authenticated" }
      : { stdout: "made-up\n" };
  if (asked.startsWith("pr ")) {
    if (world.noPictures === true) return { exitCode: 1, stdout: "", stderr: "Error: made up" };
    return {
      stdout: JSON.stringify([
        { author: { user: { id: "u1", avatarUrl: "https://pictures.example.test/ada" } } },
        { author: { app: { id: "a1", avatarUrl: "" } } },
      ]),
    };
  }
  throw new Error(`No made-up answer for ${asked}`);
};

const at7 = { cwd: "/work/web", repository: "acme/web", host: "cursor.com" };
const { action, listing, seven, step } = asks(at7);
const resume = `${(Hash.string("page2") >>> 0).toString(36)}-5`;
const cases: ReadonlyArray<ForgeCase> = [
  ...commonCases(at7, ["getChangeRequestSummary", "getChangeRequestChecks", "updateComment"]),
  {
    name: "two pages",
    steps: [
      listing(),
      listing({ cursor: { updatedBefore: later, delivered: 2, resumeAfter: resume } }),
    ],
  },
  one("a page after a restart", listing({ cursor: { delivered: 2, resumeAfter: resume } })),
  one("a list without pictures", listing(), { noPictures: true }),
  one("a merged detail", seven("getChangeRequest"), {
    pull: { state: "closed", merged: true, mergedAt: later, closedAt: later },
  }),
  one("a detail with little in it", seven("getChangeRequest"), {
    pull: {
      author: null,
      body: null,
      head: { ref: "feature" },
      labels: null,
      version: null,
      createdAt: null,
      updatedAt: null,
      changedFiles: null,
    },
  }),
  one("a detail in conflict", seven("getChangeRequest"), {
    pull: { version: { headSha: head, potentialMergeCommit: { state: "merge_conflict" } } },
    baseMoved: true,
    conflict: true,
  }),
  one("a detail that was prepared in conflict", seven("getChangeRequest"), {
    pull: {
      version: {
        headSha: head,
        baseSha: base,
        potentialMergeCommit: { state: "merge_conflict", baseSha: base },
      },
    },
  }),
  one("a detail whose base has moved", seven("getChangeRequest"), { baseMoved: true }),
  one("a detail without a squash", seven("getChangeRequest"), { squash: false, green: true }),
  one("a detail whose checks have no end", seven("getChangeRequest"), {
    circles: true,
    green: true,
  }),
  one("a detail whose checks fail", seven("getChangeRequest"), { status: 500, only: "check-runs" }),
  one("a detail whose checks are limited", seven("getChangeRequest"), {
    status: 429,
    only: "check-runs",
  }),
  one("activity whose reviews fail", seven("getChangeRequestActivity"), {
    garbage: true,
    only: "/reviews",
  }),
  one("a diff without a version", seven("getDiff"), {
    pull: { version: null, head: { ref: "feature" } },
  }),
  one("a merge on an open one", action("merge"), {
    pull: { stack: { parentPullRequest: { number: "6" } } },
  }),
  one("a merge on a merged one", action("merge"), {
    pull: { stack: { parentPullRequest: { number: 6 } } },
    parentMerged: true,
  }),
  one("a write that answers nothing", seven("comment", { body: "x" }), { silent: true }),
  one("a viewer who is signed out", step("getViewer"), { signedOut: true }),
  one("a detail without the CLI", seven("getChangeRequest"), { missing: true }),
  one("a detail while signed out", seven("getChangeRequest"), { signedOut: true }),
  one("a detail with a refused session", seven("getChangeRequest"), { status: 401 }),
  one("a detail that is forbidden", seven("getChangeRequest"), { status: 403 }),
  one("a detail that is not there", seven("getChangeRequest"), { status: 404 }),
  one("a detail over the limit", seven("getChangeRequest"), { status: 429 }),
  one("a detail that is no JSON", seven("getChangeRequest"), { garbage: true }),
  {
    name: "what is held between reads",
    steps: [
      listing(),
      seven("getChangeRequest"),
      seven("getChangeRequestChecks"),
      seven("getDiff"),
      seven("getDiff"),
      seven("comment", { body: "x" }),
      seven("getChangeRequestSummary"),
    ],
  },
];

export const cursorOrigin: Forge = { driver, run, http, unordered: true, cases };
