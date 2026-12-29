// @effect-diagnostics nodeBuiltinImport:off - `fj` keeps its accounts in a file.
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import type { SourceControlProcessInput } from "@ortres/source-control-core/server/SourceControlHost";
import { driver } from "@ortres/source-control-forgejo/server/driver";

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
  sha,
  trouble,
} from "./common.ts";
import type { Forge, ForgeCase, HttpAsked, HttpReply, Json, Reply } from "./forge.ts";

const site = "https://git.example.test";
const user = (login: string, name = "") => ({
  login,
  full_name: name,
  avatar_url: name === "" ? "" : `${site}/avatars/${login}`,
});
const ada = user("ada", "Ada");
const bob = user("bob");
const label = (id: number, name: string, color: string | null, description = "") => ({
  id,
  name,
  color,
  description,
});
const labels = [
  label(1, "bug", "d9534f", "Broken"),
  label(2, "area/web", null),
  label(3, "old", "cccccc"),
];
const repository = (more: Json = {}): Json => ({
  full_name: "acme/web",
  owner: { login: "acme" },
  permissions: { push: true, admin: false },
  archived: false,
  allow_merge_commits: true,
  allow_squash_merge: false,
  allow_rebase: true,
  allow_fast_forward_only_merge: true,
  allow_rebase_update: true,
  default_delete_branch_after_merge: false,
  ...more,
});
const pull = (more: Json = {}): Json => ({
  number: 7,
  title: "Add the café page",
  body: "What it does.",
  html_url: `${site}/acme/web/pulls/7`,
  user: ada,
  assignees: [bob],
  state: "open",
  draft: false,
  flow: 0,
  merged: false,
  mergeable: true,
  is_locked: false,
  head: { ref: "feature", label: "feature", sha: head, repo: repository({ full_name: "ada/web" }) },
  base: { ref: "main", label: "main", sha: base, repo: repository() },
  merge_base: base,
  created_at: "2026-07-01T12:00:00+02:00",
  updated_at: "2026-07-02T12:00:00+02:00",
  closed_at: null,
  merged_at: null,
  merge_commit_sha: null,
  merged_by: null,
  additions: 4,
  deletions: 1,
  changed_files: 3,
  comments: 2,
  labels: [labels[0]],
  requested_reviewers: [bob],
  ...more,
});
const comment = (id: number, author: Json | null, body: string, more: Json = {}): Json => ({
  id,
  body,
  user: author,
  created_at: at,
  updated_at: at,
  html_url: `${site}/acme/web/pulls/7#issuecomment-${id}`,
  ...more,
});
const review = (id: number, state: string, more: Json = {}): Json => ({
  id,
  body: "Read",
  user: bob,
  state,
  dismissed: false,
  submitted_at: later,
  html_url: `${site}/acme/web/pulls/7#issuecomment-${id + 100}`,
  comments_count: 0,
  ...more,
});
const reviews = [
  review(1, "APPROVED"),
  review(2, "REQUEST_CHANGES", { comments_count: 2 }),
  review(3, "COMMENT", { dismissed: true, html_url: "" }),
  review(4, "PENDING", { comments_count: 1 }),
  review(5, "REQUEST_REVIEW"),
];
const inline = (id: number, position: number, original: number, resolver: Json | null) => ({
  ...comment(id, bob, "On a line"),
  path: "src/a.ts",
  position,
  original_position: original,
  commit_id: head,
  original_commit_id: older,
  resolver,
});
const commit = (digit: string, message: string, more: Json = {}): Json => ({
  sha: digit,
  author: ada,
  commit: { message, committer: { date: later } },
  parents: [{ sha: older }],
  stats: { additions: 3, deletions: 1 },
  ...more,
});
const status = (id: number, context: string, state: string, more: Json = {}): Json => ({
  id,
  context,
  status: state,
  description: "",
  target_url: "",
  updated_at: at,
  ...more,
});
const statuses = [
  status(1, "ci/unit", "failure"),
  status(2, "ci/unit", "success", { target_url: "/acme/web/actions/runs/1", description: "Yes" }),
  status(3, "ci/lint", "warning"),
  status(4, "deploy", "pending"),
  status(5, "docs", "skipped"),
  status(6, "", "error"),
];
const reactions = [
  { content: "+1", user: ada },
  { content: "+1", user: bob },
  { content: "heart", user: bob },
  { content: "party", user: bob },
];

const route = (asked: HttpAsked, world: Json): HttpReply => {
  const wrong = trouble(asked, world);
  if (wrong !== undefined) return wrong;
  const url = new URL(asked.url);
  const path = url.pathname.replace(/^(?:\/mount)?\/api\/v1/u, "");
  const within = path.replace(/^\/repos\/[^/]+\/[^/]+/u, "");
  const page = Number(url.searchParams.get("page") ?? "1");
  // A server that caps its pages at two rows and says so in its `link` header.
  const pages = (items: ReadonlyArray<unknown>) =>
    json(
      items.slice((page - 1) * 2, page * 2),
      200,
      page * 2 < items.length ? { link: `<${site}/next>; rel="next"` } : { link: "" },
    );
  if (path === "/user") return json(ada);
  if (path === "/users/search")
    return json({ ok: true, data: [bob] }, 200, { link: `<${site}/next>; rel="next"` });
  if (asked.method !== "GET") {
    if (within === "/pulls/7/merge" && world.refuses === true)
      return json({ message: "The branch cannot be deleted" }, 500);
    return within === "/pulls/7" && asked.body.includes('"state"')
      ? json(pull({ state: "closed", closed_at: later, mergeable: false }), 201)
      : nothing;
  }
  if (within === "") return json(repository(world.repository as Json | undefined));
  if (within === "/pulls") {
    if (url.searchParams.get("poster") === "eve") return json({ message: "Nobody" }, 400);
    return pages([
      pull(),
      null,
      pull({ number: 5, state: "closed", merged: true, merged_at: later, closed_at: later }),
      pull({ number: 4, state: "closed", closed_at: later, title: "WIP: old", draft: undefined }),
      pull({
        number: 3,
        user: null,
        labels: null,
        head: { ref: "refs/pull/3/head", label: "deleted", sha: head, repo: repository() },
      }),
    ]);
  }
  if (within === "/pulls/9") {
    const location = `${site}/api/v1/repos/acme/web/pulls/7`;
    return { status: 307, reply: "", replyHeaders: { location } };
  }
  if (within === "/pulls/7") return json(pull(world.pull as Json | undefined));
  if (within === "/pulls/7.diff" || within === `/git/commits/${head}.diff`)
    return { status: 200, reply: patch };
  if (within === "/pulls/7/reviews") return pages(reviews);
  if (within === "/pulls/7/reviews/2") return json(reviews[1]);
  if (within === "/pulls/7/reviews/3") return json(reviews[2]);
  if (within === "/pulls/7/reviews/2/comments")
    return json([inline(21, 2, 0, null), inline(22, 0, 1, bob)]);
  if (within === "/pulls/7/commits")
    return pages([
      commit(older, "First\n\nWhy"),
      commit(head, "Second", { author: null, stats: null }),
    ]);
  if (within === `/git/commits/${head}`) return json(commit(head, "Second"));
  if (within === "/issues/7/comments")
    return json([comment(11, ada, "A remark", { updated_at: later }), comment(10, null, "Ghost")]);
  if (within === "/issues/7/reactions") return pages(reactions);
  if (/^\/issues\/comments\/\d+\/reactions$/u.test(within))
    return within.includes("/11/") ? json(reactions.slice(0, 1)) : json(null);
  if (within === "/branches/main")
    return json({
      enable_status_check: true,
      status_check_contexts: world.contexts ?? ["ci/*", "sign-off"],
    });
  if (within === `/statuses/${head}`) return pages(statuses);
  if (within === "/labels") return pages(labels);
  if (within === "/assignees") return json([ada, bob]);
  if (within.startsWith("/contents/")) {
    const old = [base, older].includes(url.searchParams.get("ref") ?? "");
    const text = old ? "one\ntwo\n" : "one\ntwo!\ncafé\n";
    return json({ content: Buffer.from(text).toString("base64"), encoding: "base64" });
  }
  return json({ message: "Nothing here" }, 404);
};

const run = (input: SourceControlProcessInput, world: Json): Reply => {
  const { command, args } = input;
  const mount = world.mount === true ? `${site}/mount` : site;
  if (command === "git")
    return {
      stdout:
        world.remote === "ssh"
          ? "origin\tgit@git.example.test:acme/web.git (fetch)\n"
          : `origin\t${mount}/acme/web.git (fetch)\norigin\t${mount}/acme/web.git (push)\n`,
    };
  const gt = world.gt === true || world.mount === true;
  if (command === "fj") {
    if (gt || world.missing === true) return { missing: true };
    return world.signedOut === true ? { failureKind: "authentication" } : { stdout: "ada\n" };
  }
  if (command !== "gt") throw new Error(`Forgejo runs no ${command}`);
  if (!gt) return { missing: true };
  if (args[0] === "auth")
    return {
      stdout: JSON.stringify([
        { host: mount, user: "ada", active: true, credential_available: true },
        { host: "https://other.example.test", user: "eve", active: true },
      ]),
    };
  const {
    status: code,
    reply,
    replyHeaders,
  } = route(
    {
      method: args[args.indexOf("--method") + 1] ?? "GET",
      url: args.at(-1) ?? "",
      headers: {},
      body: input.stdin ?? "",
    },
    world,
  );
  const link = replyHeaders?.link;
  return {
    exitCode: code >= 400 ? 1 : 0,
    stdout: reply,
    stderr: `HTTP/1.1 ${code} Made up\n${link === undefined ? "" : `link: ${link}\n`}`,
  };
};

const at7 = { cwd: "/work/web", repository: "acme/web", host: "git.example.test" };
const { action, file, listing, seven, step } = asks(at7);
const mark = (subjectId: string) =>
  seven("setReaction", { subjectId, content: "thumbs-down", reacted: true });
const cases: ReadonlyArray<ForgeCase> = [
  ...commonCases(at7, [
    "getChangeRequestPreview",
    "getChangeRequestSummary",
    "getChangeRequestChecks",
    "getDiffFileContents",
    "getFileRevisions",
    "listLabelCandidates",
    "setLabels",
    "listRepositoryLabels",
    "searchRepositoryAuthors",
    "updateComment",
  ]),
  one("one label", listing({ filters: { labels: [["one", "two"], [" BUG "]] } })),
  one("an unknown author", listing({ filters: { author: "eve" } })),
  one("the next page", listing({ limit: 1, cursor: { updatedBefore: at, delivered: 3 } })),
  one("two of a list", listing({ limit: 2 })),
  one("a pull request that has moved", step("getChangeRequestSummary", { number: 9 })),
  one("a merged detail", seven("getChangeRequest"), {
    pull: {
      state: "closed",
      merged: true,
      merged_at: later,
      closed_at: later,
      merged_by: bob,
      merge_commit_sha: sha("f"),
      merge_base: older,
    },
  }),
  one("a detail with little in it", seven("getChangeRequest"), {
    pull: {
      body: null,
      user: null,
      assignees: null,
      draft: undefined,
      title: "[WIP] Add",
      mergeable: undefined,
      head: { ref: "refs/pull/7/head", label: "gone", sha: head, repo: null },
      merge_base: undefined,
      additions: null,
      changed_files: null,
      labels: null,
      requested_reviewers: null,
    },
    repository: { permissions: undefined, allow_merge_commits: undefined },
  }),
  one("a detail that a reader may only read", seven("getChangeRequest"), {
    pull: { user: bob, is_locked: true },
    repository: { permissions: { push: false, admin: false } },
  }),
  one("a detail of an archive", seven("getChangeRequest"), { repository: { archived: true } }),
  one("checks without their rule", seven("getChangeRequestChecks"), {
    status: 403,
    only: "/branches/",
  }),
  one("a rule that cannot be read", seven("getChangeRequestChecks"), {
    contexts: ["ci/{unit,lint}", "ci/??nt"],
  }),
  one("a fast-forward", action("merge", { mergeMethod: "fast-forward" })),
  one("a rebase and merge", action("merge", { mergeMethod: "rebase" })),
  one("a merge whose branch stays", action("merge"), {
    refuses: true,
    repository: { default_delete_branch_after_merge: true },
    pull: { merged: true },
  }),
  one("a refused merge", action("merge"), { refuses: true }),
  one("a reaction to a review", mark("review:2")),
  one("a reaction to a review without a link", mark("review:3")),
  one("a reaction to an odd review", mark("review:x")),
  one("a reaction to an odd comment", mark("x")),
  one("a file that is not there", file("src/a.ts"), {
    status: 404,
    only: "/ada/web/contents/",
  }),
  one("a list over SSH", listing(), { remote: "ssh" }),
  one("a preview without a command", seven("getChangeRequestPreview"), { missing: true }),
  one("a preview while signed out", seven("getChangeRequestPreview"), { signedOut: true }),
  // A detail asks for three things at once, so which of them fails first differs from run to run.
  ...[false, true].flatMap((gt) => {
    const by = gt ? "through gt" : "through fj";
    return [401, 403, 404, 429, 500]
      .map((code) => one(`${code} ${by}`, seven("getChangeRequestPreview"), { gt, status: code }))
      .concat(one(`no JSON ${by}`, seven("getChangeRequestPreview"), { gt, garbage: true }));
  }),
  one("a viewer through gt", step("getViewer"), { gt: true }),
  one("a list through gt", listing({ limit: 3 }), { gt: true }),
  one("a detail through gt", seven("getChangeRequest"), { gt: true }),
  one("a comment through gt", seven("comment", { body: "Seen ✓" }), { gt: true }),
  one("a detail below a path", seven("getChangeRequest"), { mount: true }),
  {
    name: "an account that is held",
    steps: [step("getViewer"), step("getViewer")],
  },
];

export const forgejo: Forge = {
  driver,
  environment: (home) => {
    const folder = NodePath.join(home, "forgejo-cli");
    NodeFS.mkdirSync(folder, { recursive: true });
    const hosts = { "git.example.test": { type: "Application", token: "made-up" } };
    NodeFS.writeFileSync(NodePath.join(folder, "keys.json"), JSON.stringify({ hosts }));
    return { XDG_DATA_HOME: home };
  },
  unordered: true,
  run,
  http: route,
  cases,
};
