// Records Node's answers to `cases.json` of the folders of METHODS, from a throwaway server over a
// fake GitHub, as `record.mjs` does for the first four methods. This one also runs on Windows.
// Run from anywhere: node rust/fixtures/golden/pullRequests/record-writes.mjs
// RECORD_SOURCE names another checkout to run the server from, when this one has no packages.
import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodeHttp from "node:http";
import * as NodeNet from "node:net";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import * as NodeSqlite from "node:sqlite";
import * as NodeURL from "node:url";

const METHODS = [
  "comment",
  "updateComment",
  "update",
  "submitReview",
  "replyToThread",
  "setReaction",
  "requestReviewers",
  "setLabels",
  "runAction",
];
const windows = process.platform === "win32";
const golden = NodePath.resolve(import.meta.dirname, "..");
const repository = process.env.RECORD_SOURCE ?? NodePath.resolve(golden, "../../..");
const bin = NodePath.join(repository, "apps/server/src/bin.ts");
const OLD = "1".repeat(40);
const NEW = "2".repeat(40);

const json = (body, status = 200) => ({ status, body: JSON.stringify(body) });
const data = (fields) => json({ data: fields });
const graphQlError = (message, type) =>
  json({ data: null, errors: [{ message, ...(type ? { type } : {}) }] });
const notFound = json({ message: "Not Found" }, 404);

/**
 * 7 is open; 8 is one the viewer may only read; 9 does not exist; 10 is merged; 11 is closed and
 * its author is gone; 12 goes through a merge queue and refuses reviews; 13 merges without saying
 * so; 14 credits an agent; 15 has conflicts; 16 waits for its checks.
 */
const person = (login) => ({
  __typename: "User",
  id: `U_${login}`,
  login,
  name: null,
  avatarUrl: `https://avatars.example/${login}`,
});
const merged = new Set([10]);
function summaryOf(number, changes = {}) {
  const isMerged = merged.has(number);
  return {
    number,
    title: `Change ${number}`,
    url: `https://github.com/acme/web/pull/${number}`,
    headRefName: `feature-${number}`,
    baseRefName: "main",
    state: isMerged ? "MERGED" : "OPEN",
    isDraft: false,
    updatedAt: "2026-03-02T10:00:00Z",
    mergedAt: isMerged ? "2026-03-02T10:00:00Z" : null,
    closedAt: isMerged ? "2026-03-02T10:00:00Z" : null,
    headRefOid: NEW,
    author: number === 11 ? null : person("mona"),
    autoMergeRequest: null,
    ...changes,
  };
}

const numberOf = (id) => Number(/_(\d+)/.exec(id)?.[1] ?? /\d+/.exec(id)?.[0]);
const acted = (field, pullRequest) => data({ [field]: { pullRequest } });

function permissions(number) {
  const mayWrite = number !== 8;
  return {
    mergeCommitAllowed: true,
    squashMergeAllowed: true,
    rebaseMergeAllowed: true,
    autoMergeAllowed: true,
    viewerPermission: mayWrite ? "WRITE" : "READ",
    pullRequest: {
      viewerCanUpdate: mayWrite,
      viewerDidAuthor: false,
      headRepository: { viewerPermission: mayWrite ? "WRITE" : "READ" },
    },
  };
}

function core(number) {
  const { pullRequest, ...repository } = permissions(number);
  return {
    ...repository,
    pullRequest: {
      ...summaryOf(number),
      body: "Text",
      mergeable: "MERGEABLE",
      mergeStateStatus: "CLEAN",
      reviewDecision: null,
      additions: 1,
      deletions: 1,
      changedFiles: 1,
      createdAt: "2026-03-01T10:00:00Z",
      mergeCommit: null,
      mergedBy: null,
      isCrossRepository: false,
      maintainerCanModify: false,
      headRepositoryOwner: { __typename: "Organization", login: "acme" },
      headRepository: { nameWithOwner: "acme/web", ...pullRequest.headRepository },
      headRef: { id: `REF_${number}` },
      mergeQueueRemovals: { nodes: [] },
      viewerCanUpdate: pullRequest.viewerCanUpdate,
      viewerDidAuthor: false,
      viewerCanUpdateBranch: number === 16,
      baseRef: { compare: { behindBy: number === 16 ? 2 : 0 } },
      reviewRequests: { nodes: [] },
      labels: { nodes: [] },
      commits: { nodes: [{ commit: { statusCheckRollup: null } }] },
    },
  };
}

function read(name, variables) {
  const { number } = variables;
  if (number === 9)
    return graphQlError(
      "Could not resolve to a PullRequest with the number of 9.",
      "NOT_FOUND",
    );
  switch (name) {
    case "ViewerPermissions":
      return data({ repository: permissions(number) });
    case "PullRequestCore":
      return data({ repository: core(number) });
    case "PullRequestNodeId":
      return data({ repository: { pullRequest: { id: `PR_${number}` } } });
    case "PullRequestSubject": {
      const of = { id: `PR_${numberOf(variables.subjectId)}` };
      const kind = variables.subjectId.startsWith("T")
        ? { __typename: "PullRequestReviewThread", threadPullRequest: of }
        : variables.subjectId.startsWith("RC")
          ? { __typename: "PullRequestReviewComment", reviewCommentPullRequest: of }
          : { __typename: "IssueComment", pullRequest: of };
      return data({
        repository: { pullRequest: { id: `PR_${number}` } },
        node: { id: variables.subjectId, ...kind },
      });
    }
    case "PullRequestActionState":
      return data({
        repository: {
          pullRequest: {
            id: `PR_${number}`,
            headRefOid: NEW,
            isMergeQueueEnabled: number === 12,
            mergeStateStatus: number === 16 ? "BLOCKED" : "CLEAN",
            baseRef: { compare: { behindBy: 2 } },
          },
        },
      });
    case "PullRequestMergeMessage":
      return data({
        repository: {
          pullRequest: {
            isMergeQueueEnabled: number === 12,
            headRefOid: NEW,
            viewerMergeBodyText:
              number === 14
                ? "Why it changed.\n\nCo-authored-by: Codex <codex@openai.com>"
                : "Why it changed.",
          },
        },
      });
    case "PullRequestBranchToDelete": {
      const { state, headRefName, baseRefName, headRefOid } = summaryOf(number);
      const headRepository = { id: "R_web" };
      return data({
        repository: {
          pullRequest: { state, headRefName, baseRefName, headRefOid, headRepository },
        },
      });
    }
    case "PullRequestSourceBranch":
      return data({
        node: {
          __typename: "Repository",
          defaultBranchRef: { name: "main" },
          ref: { target: { __typename: "Commit", oid: NEW } },
        },
      });
    default:
      return undefined;
  }
}

function write(name, variables) {
  const input = variables.input ?? variables;
  const number = numberOf(input.pullRequestId ?? "0");
  switch (name) {
    case "AddComment":
      return data({ addComment: { clientMutationId: null } });
    case "UpdateIssueComment":
      return variables.commentId === "IC_7_locked"
        ? graphQlError("You cannot edit this comment.", "FORBIDDEN")
        : data({ updateIssueComment: { issueComment: { id: variables.commentId } } });
    case "UpdateReviewComment":
      return data({
        updatePullRequestReviewComment: { pullRequestReviewComment: { id: variables.commentId } },
      });
    case "UpdatePullRequest":
      return number === 8
        ? graphQlError("mona does not have permission to update this pull request.", "FORBIDDEN")
        : acted("updatePullRequest", { id: input.pullRequestId });
    case "AddReviewThreadReply":
      return data({ addPullRequestReviewThreadReply: { comment: { id: "RC_70" } } });
    case "AddReaction":
      return data({ addReaction: { reaction: { content: variables.content } } });
    case "RemoveReaction":
      return data({ removeReaction: { reaction: { content: variables.content } } });
    case "ClosePullRequest":
      return acted(
        "closePullRequest",
        summaryOf(number, { state: "CLOSED", closedAt: "2026-03-03T10:00:00Z" }),
      );
    case "ReopenPullRequest":
      return acted("reopenPullRequest", summaryOf(number));
    case "UpdatePullRequestBranch":
      return acted("updatePullRequestBranch", summaryOf(number, { headRefOid: "3".repeat(40) }));
    case "RevertPullRequest":
      return data({ revertPullRequest: { revertPullRequest: { id: "PR_20" } } });
    case "DeletePullRequestBranch":
      return data({ updateRefs: { clientMutationId: null } });
    case "EnablePullRequestAutoMerge":
      return acted(
        "enablePullRequestAutoMerge",
        summaryOf(number, { autoMergeRequest: { mergeMethod: input.mergeMethod } }),
      );
    case "MergePullRequest":
      if (number === 15) return graphQlError("Pull Request has merge conflicts", "UNPROCESSABLE");
      if (number === 13) {
        merged.add(13);
        return data({ mergePullRequest: { pullRequest: null } });
      }
      return acted(
        "mergePullRequest",
        summaryOf(number, {
          state: "MERGED",
          mergedAt: "2026-03-03T10:00:00Z",
          closedAt: "2026-03-03T10:00:00Z",
        }),
      );
    default:
      return undefined;
  }
}

/** `PullRequestSummary`, asked under one alias per pull request. */
function summaries(query, variables) {
  const answer = {};
  for (const [, alias, number] of query.matchAll(
    /(\w+):repository\([^)]*\)\{(?:\w+:)?pullRequest\(number:\$(\w+)\)/g,
  )) {
    const { headRefOid: _, autoMergeRequest: __, ...summary } = summaryOf(variables[number]);
    answer[alias] = {
      pullRequest: {
        ...summary,
        mergeable: "MERGEABLE",
        reviewDecision: null,
        additions: 1,
        deletions: 1,
        changedFiles: 1,
        latestReviews: { nodes: [] },
        commits: { nodes: [{ commit: { statusCheckRollup: null } }] },
        stack: null,
        stackEntry: null,
      },
    };
  }
  return Object.keys(answer).length === 0 ? undefined : data(answer);
}

function graphQl({ query, operationName, variables = {} }) {
  const name = operationName ?? /^(?:query|mutation) (\w+)/.exec(query)?.[1];
  return read(name, variables) ?? write(name, variables) ?? summaries(query, variables);
}

const label = { id: 1, name: "bug" };
function rest(method, path) {
  if (path === "user") return json({ id: 1, login: "octocat" });
  if (path === "repos/acme/web/stacks?pull_request=7")
    return json([
      {
        number: 3,
        url: "https://api.github.com/repos/acme/web/stacks/3",
        base: { ref: "main" },
        pull_requests: [
          { number: 7, head: { ref: "feature-7", sha: NEW }, state: "open", draft: false },
          { number: 16, head: { ref: "feature-16", sha: OLD }, state: "open", draft: false },
        ],
      },
    ]);
  if (path.startsWith("repos/acme/web/actions/runs?")) return json({ workflow_runs: [] });
  if (path === "repos/acme/web/pulls/7/merge-async") {
    merged.add(7);
    return json({ status: "merged", details: { message: "Merged" } }, 202);
  }
  if (/^repos\/acme\/web\/pulls\/[78]\/reviews$/.test(path)) return json({ id: 1 });
  if (path === "repos/acme/web/pulls/12/reviews")
    return json(
      {
        message: "Unprocessable Entity",
        errors: ["Can not approve your own pull request"],
      },
      422,
    );
  if (path === "repos/acme/web/pulls/7/requested_reviewers")
    return json({ number: 7 }, method === "POST" ? 201 : 200);
  if (path === "repos/acme/web/pulls/12/requested_reviewers")
    return json(
      { message: "Reviews may only be requested from collaborators.", errors: [] },
      422,
    );
  if (path.startsWith("repos/acme/web/issues/7/labels")) return json([label]);
  if (path === "repos/acme/web/issues/12/labels")
    return json({ message: "Must have push access to add labels." }, 403);
  return undefined;
}

const root = NodeFS.realpathSync.native(
  NodeFS.mkdtempSync(NodePath.join(NodeOS.tmpdir(), "pr-golden-")),
);
const socket = windows
  ? `\\\\.\\pipe\\${NodePath.basename(root)}`
  : NodePath.join(root, "gh.sock");
/** Every exchange of the fake, under the method that was being asked. */
const exchanges = [];
const unanswered = [];
let asking = "startup";

const fake = NodeHttp.createServer((request, response) => {
  const chunks = [];
  request.on("data", (chunk) => chunks.push(chunk));
  request.on("end", () => {
    const path = request.url.replace(/^\//, "");
    const body = chunks.length === 0 ? null : JSON.parse(Buffer.concat(chunks).toString());
    const found = path === "graphql" ? graphQl(body) : rest(request.method, path);
    if (found === undefined) unanswered.push({ asking, path, body });
    const answer = found ?? notFound;
    exchanges.push({ asking, method: request.method, path, body, answer });
    response.writeHead(answer.status, { "content-type": "application/json" });
    response.end(answer.body);
  });
});

const free = () =>
  new Promise((resolve) => {
    const probe = NodeNet.createServer().listen(0, "127.0.0.1", () => {
      const { port } = probe.address();
      probe.close(() => resolve(port));
    });
  });

const bins = NodePath.join(root, "bin");
const workspace = NodePath.join(root, "web");
const home = NodePath.join(root, "home");
const base = NodePath.join(root, "base");
const temp = NodePath.join(root, "temp");
for (const folder of [bins, workspace, home, base, temp]) NodeFS.mkdirSync(folder);
NodeFS.mkdirSync(NodePath.join(base, "userdata"));
// Read by the merges alone.
NodeFS.writeFileSync(
  NodePath.join(base, "userdata", "settings.json"),
  JSON.stringify({ removeAgentCreditsOnMerge: true }),
);
if (windows) {
  NodeFS.writeFileSync(
    NodePath.join(bins, "gh.cmd"),
    [
      "@echo off",
      'if "%~1 %~2"=="auth token" (echo gho_fake& exit /b 0)',
      `if "%~1 %~2 %~3"=="config get http_unix_socket" (echo ${socket}& exit /b 0)`,
      "exit /b 1",
      "",
    ].join("\r\n"),
  );
} else {
  NodeFS.writeFileSync(
    NodePath.join(bins, "gh"),
    `#!/bin/sh
case "$1 $2 $3" in
  "auth token "*) echo gho_fake ;;
  "config get http_unix_socket") echo '${socket}' ;;
  *) exit 1 ;;
esac
`,
    { mode: 0o755 },
  );
}
const git = NodeChildProcess.execFileSync(windows ? "where.exe" : "which", ["git"], {
  encoding: "utf8",
})
  .split(/\r?\n/)[0]
  .trim();
const guard = NodeURL.pathToFileURL(NodePath.join(import.meta.dirname, "only-this-machine.mjs"));
const env = {
  HOME: home,
  USERPROFILE: home,
  APPDATA: NodePath.join(home, "AppData", "Roaming"),
  LOCALAPPDATA: NodePath.join(home, "AppData", "Local"),
  PATH: [
    bins,
    NodePath.dirname(process.execPath),
    NodePath.dirname(git),
    // `cmd.exe`, which runs the fake.
    ...(windows ? [NodePath.join(process.env.SystemRoot, "System32")] : []),
  ].join(NodePath.delimiter),
  TMPDIR: temp,
  TEMP: temp,
  TMP: temp,
  GIT_ALLOW_PROTOCOL: "file",
  GIT_CONFIG_NOSYSTEM: "1",
  RECORDING_BIN: bins,
  NODE_OPTIONS: `--import=${guard}`,
  ...(windows
    ? {
        SystemRoot: process.env.SystemRoot,
        ComSpec: process.env.ComSpec,
        PATHEXT: ".COM;.EXE;.BAT;.CMD",
      }
    : { SHELL: "/bin/sh" }),
};
const run = (args, cwd = repository) =>
  NodeChildProcess.execFileSync(args[0], args.slice(1), { cwd, env, encoding: "utf8" });
run([git, "init", "--quiet"], workspace);
run([git, "remote", "add", "origin", "https://github.com/acme/web.git"], workspace);

let server;
try {
  await new Promise((resolve) => fake.listen(socket, resolve));
  run([process.execPath, bin, "project", "add", workspace, "--title", "Web", "--base-dir", base]);
  const port = await free();
  const log = NodeFS.openSync(NodePath.join(root, "server.log"), "w");
  server = NodeChildProcess.spawn(
    process.execPath,
    [bin, "--base-dir", base, "--port", `${port}`, "--no-browser"],
    // Not the repository: the server may add its own folder as a project.
    { cwd: workspace, env, stdio: ["ignore", log, log] },
  );
  const url = `http://127.0.0.1:${port}`;
  for (let tries = 0; ; tries++) {
    if (
      await fetch(url).then(
        () => true,
        () => false,
      )
    )
      break;
    if (tries > 600 || server.exitCode !== null) throw new Error("The server did not start.");
    await new Promise((resolve) => setTimeout(resolve, 200));
  }
  const token = NodePath.join(root, "token");
  NodeFS.writeFileSync(
    token,
    run([process.execPath, bin, "auth", "session", "issue", "--base-dir", base, "--token-only"]),
  );
  const database = new NodeSqlite.DatabaseSync(NodePath.join(base, "userdata", "statev2.sqlite"), {
    readOnly: true,
  });
  const { project_id: projectId } = database
    .prepare("SELECT project_id FROM projection_projects WHERE title = ?")
    .get("Web");
  database.close();

  for (const method of METHODS) {
    const folder = NodePath.join(golden, `pullRequests.${method}`);
    const cases = JSON.parse(NodeFS.readFileSync(NodePath.join(folder, "cases.json"), "utf8"));
    asking = method;
    const sent = NodePath.join(root, "cases.json");
    const out = NodePath.join(root, "out.ndjson");
    NodeFS.writeFileSync(sent, JSON.stringify(cases).replaceAll('"p1"', JSON.stringify(projectId)));
    await new Promise((resolve, reject) => {
      const client = NodeChildProcess.spawn(
        process.execPath,
        [
          "scripts/rust-rpc-golden.ts",
          "--url",
          url,
          "--token-file",
          token,
          "--cases",
          sent,
          "--out",
          out,
        ],
        { cwd: NodePath.join(repository, "apps/server"), env, stdio: "inherit" },
      );
      client.on("exit", (code) => (code === 0 ? resolve() : reject(new Error(`client ${code}`))));
    });
    const answers = NodeFS.readFileSync(out, "utf8")
      .replaceAll(projectId, "p1")
      .replaceAll(JSON.stringify(root).slice(1, -1), "<ROOT>");
    NodeFS.writeFileSync(NodePath.join(folder, "node.ndjson"), answers);
    const host = exchanges
      .filter((exchange) => exchange.asking === method)
      .map(({ asking: _, ...exchange }) => exchange);
    NodeFS.writeFileSync(NodePath.join(folder, "host.json"), `${JSON.stringify(host, null, 2)}\n`);
  }
  if (unanswered.length > 0) console.log("UNANSWERED", JSON.stringify(unanswered, null, 2));
  console.log("startup requests", exchanges.filter((e) => e.asking === "startup").length);
} finally {
  if (server && server.exitCode === null) {
    const gone = new Promise((resolve) => server.once("exit", resolve));
    server.kill();
    await gone;
  }
  fake.close();
  fake.closeAllConnections();
  if (process.env.KEEP) console.log(root);
  else NodeFS.rmSync(root, { recursive: true, force: true });
}
