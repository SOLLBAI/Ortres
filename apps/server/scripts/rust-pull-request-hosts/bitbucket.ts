import { driver } from "@ortres/source-control-bitbucket/server/driver";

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
  patch,
  trouble,
} from "./common.ts";
import type { Forge, ForgeCase, HttpAsked, HttpReply, Json } from "./forge.ts";

const api = "https://api.bitbucket.org/2.0";
const user = (nickname: string, name: string | null = null) => ({
  uuid: `{${nickname}}`,
  nickname,
  display_name: name,
  links: name === null ? null : { avatar: { href: `https://bitbucket.example.test/${nickname}` } },
});
const ada = user("ada", "Ada");
const bob = user("bob");
const app = { uuid: "{app}", display_name: "Build app" };

const pull = (more: Json = {}): Json => ({
  id: 7,
  title: "Add the café page",
  description: "What it does.",
  state: "OPEN",
  draft: false,
  author: ada,
  source: {
    branch: { name: "feature" },
    commit: { hash: "bbbbbbbbbbbb" },
    repository: { full_name: "ada/web" },
  },
  destination: { branch: { name: "main" }, commit: { hash: "aaaaaaaaaaaa" } },
  created_on: "2026-07-01T10:00:00.123456+00:00",
  updated_on: "2026-07-02T12:00:00+02:00",
  closed_on: null,
  reviewers: [bob, app],
  participants: [
    { user: bob, role: "REVIEWER", approved: true, state: "approved", participated_on: later },
    { user: app, role: "REVIEWER", approved: true, state: null, participated_on: at },
    { user: ada, role: "PARTICIPANT", approved: false, state: null, participated_on: at },
  ],
  links: { html: { href: "https://bitbucket.org/acme/web/pull-requests/7" } },
  ...more,
});
const comment = (id: number, author: Json, raw: string, more: Json = {}) => ({
  id,
  content: { raw },
  user: author,
  created_on: at,
  links: { html: { href: `https://bitbucket.org/acme/web/pull-requests/7#comment-${id}` } },
  ...more,
});
const comments = [
  comment(11, ada, "A remark"),
  comment(12, bob, "On a line", { inline: { path: "src/a.ts", from: null, to: 2 } }),
  comment(13, ada, "Right", { parent: { id: 12 }, created_on: later }),
  comment(14, bob, "Before", {
    inline: { path: "src/a.ts", from: 1, to: null, outdated: true },
    resolution: { type: "comment_resolution" },
  }),
  comment(15, bob, "Away", { deleted: true }),
  comment(16, bob, "Not yet", { pending: true }),
  comment(17, bob, "  "),
  { id: "not a number" },
];
const status = (key: string, state: string, more: Json = {}) => ({
  key,
  name: key,
  state,
  ...more,
});
const statuses = [
  status("unit", "FAILED"),
  status("unit", "SUCCESSFUL", { url: "https://ci.example.test/1", description: "Passed" }),
  status("lint", "INPROGRESS"),
  status("deploy", "STOPPED"),
  status("odd", "UNHEARD-OF"),
  { state: "FAILED" },
];
const members = [{ user: ada }, { user: bob }, { user: app }, { user: { nickname: "no-id" } }];
const pages = (path: string, first: ReadonlyArray<unknown>, second: ReadonlyArray<unknown>) => ({
  first: { values: first, next: `${api}${path}?page=2` },
  second: { values: second },
});

const http = (asked: HttpAsked, world: Json): HttpReply => {
  const wrong = trouble(asked, world);
  if (wrong !== undefined) return wrong;
  const url = new URL(asked.url);
  const path = url.pathname.replace(/^\/2\.0/u, "");
  const second = url.searchParams.get("page") === "2";
  const within = path.replace("/repositories/acme/web", "");
  if (path === "/user") return json(world.nameless === true ? {} : ada);
  if (path === "/workspaces/acme/members")
    return json({ values: members, ...(world.many === true ? { next: `${api}${path}` } : {}) });
  if (path === "/user/workspaces/acme/permissions/repositories")
    return json({ values: [{ permission: world.permission ?? "write" }] });
  if (asked.method === "GET") {
    if (within === "/pullrequests") {
      const { first, second: last } = pages(
        path,
        [pull(world.pull as Json | undefined), { id: "not a number" }],
        [pull({ id: 5, title: "Another", state: "SUPERSEDED", draft: true, reviewers: null })],
      );
      if (world.elsewhere === true)
        return json({ ...first, next: "https://elsewhere.example.test/2.0/page" });
      return json(second ? last : first);
    }
    if (within === "/pullrequests/7") return json(pull(world.pull as Json | undefined));
    if (within === "/pullrequests/7/diff") {
      const location = `${api}/repositories/acme/web/diff/ada/web:bbbbbbbbbbbb`;
      return { status: 302, reply: "", replyHeaders: { location } };
    }
    if (within.startsWith("/diff/")) return { status: 200, reply: patch };
    if (within === "/pullrequests/7/diffstat") {
      const { first, second: last } = pages(
        path,
        [{ lines_added: 2, lines_removed: 1 }, { lines_added: "x" }],
        [{ lines_added: 0, lines_removed: 1 }],
      );
      return json(second ? last : first);
    }
    if (within === "/pullrequests/7/conflicts")
      return json({ values: world.conflicts === true ? [{ path: "src/a.ts" }] : [] });
    if (within === "/pullrequests/7/comments") {
      const { first, second: last } = pages(path, comments.slice(0, 2), comments.slice(2));
      return json(second ? last : first);
    }
    if (within === "/pullrequests/7/commits") {
      const { first, second: last } = pages(
        path,
        [
          { hash: head, message: "Third\n\nWhy", date: later, author: { raw: "Ada", user: ada } },
          { hash: base, message: "Second", date: at, author: { raw: "Bob <bob@example.test>" } },
        ],
        [{ hash: older, date: at }, { hash: "no date" }],
      );
      return json(second ? last : first);
    }
    if (within === "/pullrequests/7/statuses") {
      const { first, second: last } = pages(path, statuses.slice(0, 1), statuses.slice(1));
      return json(second ? last : first);
    }
    return json({ error: { message: "No such page" } }, 404);
  }
  if (world.task === true) return json({ task_status: "PENDING" }, 202);
  if (within === "/pullrequests/7/merge") return json(pull({ state: "MERGED" }));
  if (within === "/pullrequests/7/decline") return json(pull({ state: "DECLINED" }));
  return asked.method === "DELETE" ? nothing : json({});
};

const at7 = { cwd: "/work/web", repository: "acme/web", host: "bitbucket.org" };
const { action, listing, seven, step } = asks(at7);
const closed = "2026-07-03T10:00:00+00:00";
const cases: ReadonlyArray<ForgeCase> = [
  ...commonCases(at7, [
    "getChangeRequestPreview",
    "getChangeRequestChecks",
    "getFileRevisions",
    "updateComment",
  ]),
  one("a rebase and merge", action("merge", { mergeMethod: "rebase" })),
  one("a merge that runs on", action("merge"), { task: true }),
  one(
    "the next page",
    listing({ cursor: { updatedBefore: "2026-07-02T10:00:00Z", delivered: 2, seenAt: [7, 5] } }),
  ),
  one("a page from an unreadable time", listing({ cursor: { updatedBefore: "x", delivered: 0 } })),
  one("a next page elsewhere", listing(), { elsewhere: true }),
  one("a repository of three names", step("listChangeRequests", { repository: "a/b/c" })),
  one("a merged detail", seven("getChangeRequest"), {
    pull: { state: "MERGED", closed_on: closed },
  }),
  one("a declined detail", seven("getChangeRequest"), {
    pull: { state: "DECLINED", closed_on: closed },
  }),
  one("a detail with little in it", seven("getChangeRequest"), {
    pull: {
      description: null,
      author: null,
      source: { branch: { name: "feature" } },
      reviewers: null,
      participants: null,
    },
  }),
  one("a detail in conflict without write access", seven("getChangeRequest"), {
    conflicts: true,
    permission: "read",
  }),
  one("a detail whose checks fail", seven("getChangeRequest"), { status: 500, only: "/statuses" }),
  one("a detail whose checks are limited", seven("getChangeRequest"), {
    status: 429,
    only: "/statuses",
  }),
  one("permissions that are withheld", seven("getViewerPermissions"), {
    status: 403,
    only: "/permissions/",
  }),
  one("activity without comments", seven("getChangeRequestActivity"), {
    garbage: true,
    only: "/comments",
  }),
  one("a viewer without a name", step("getViewer"), { nameless: true }),
  one("more reviewers than a page", seven("listReviewerCandidates"), { many: true }),
  one("a detail while signed out", seven("getChangeRequest"), { status: 401 }),
  one("a detail that is forbidden", seven("getChangeRequest"), { status: 403 }),
  one("a detail that is not there", seven("getChangeRequest"), { status: 404 }),
  one("a detail that is no JSON", seven("getChangeRequest"), { garbage: true }),
  {
    name: "a pause of the whole host",
    world: { status: 429 },
    steps: [listing(), listing(), seven("comment", { body: "Still sent" })],
  },
  {
    name: "revisions that are held",
    steps: [
      seven("getFileRevisions", { paths: ["src/a.ts"] }),
      seven("getFileRevisions", { paths: ["gone.ts"] }),
    ],
  },
];

export const bitbucket: Forge = {
  driver,
  environment: () => ({
    ORTRES_BITBUCKET_EMAIL: "ada@example.test",
    ORTRES_BITBUCKET_API_TOKEN: "made-up",
  }),
  run: ({ command }) => {
    throw new Error(`Bitbucket runs no ${command}`);
  },
  http,
  cases,
};
