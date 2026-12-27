// Records Node's answers to `cases.json` of the four folders beside this one, from a throwaway
// server over a fake GitHub. The server reaches the fake through `gh config get http_unix_socket`,
// which a fake `gh` answers. Run from the repository root: node rust/fixtures/golden/pullRequests/record.mjs
import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodeHttp from "node:http";
import * as NodeNet from "node:net";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import * as NodeSqlite from "node:sqlite";

const METHODS = ["diffFileContents", "filesViewed", "setThreadResolution", "stack"];
const golden = NodePath.resolve(import.meta.dirname, "..");
const repository = NodePath.resolve(golden, "../../..");
const bin = NodePath.join(repository, "apps/server/src/bin.ts");
const OLD = "1".repeat(40);
const NEW = "2".repeat(40);

const json = (body, status = 200) => ({ status, body: JSON.stringify(body) });
const text = (body) => ({ status: 200, body });
const notFound = json({ message: "Not Found" }, 404);
const pullData = (fields) => json({ data: { repository: fields } });
const graphQlError = (message) => json({ errors: [{ message }] });

const DIFF = [
  "diff --git a/src/a.ts b/src/a.ts",
  "index 1111111..2222222 100644",
  "--- a/src/a.ts",
  "+++ b/src/a.ts",
  "@@ -1 +1 @@",
  "-one",
  "+two",
  "diff --git a/src/b.ts b/src/b.ts",
  "new file mode 100644",
  "index 0000000..3333333",
  "--- /dev/null",
  "+++ b/src/b.ts",
  "@@ -0,0 +1 @@",
  "+new",
  "",
].join("\n");

const stack = {
  number: 3,
  url: "https://api.github.com/repos/acme/web/stacks/3",
  base: { ref: "main" },
  pull_requests: [
    { number: 7, head: { ref: "feature", sha: NEW }, state: "open", draft: false },
    { number: 11, head: { ref: "feature-2", sha: OLD }, state: "open", draft: true },
  ],
};

/** Pull request 7 answers, 8 is one the viewer may only read and has no stack, 9 fails. */
function graphQl(query, variables) {
  const number = variables.number;
  if (query.includes("viewerViewedState")) {
    if (number === 9)
      return graphQlError("Could not resolve to a PullRequest with the number of 9.");
    return pullData({
      pullRequest: {
        files: {
          nodes: [
            { path: "src/a.ts", viewerViewedState: "VIEWED" },
            { path: "src/b.ts", viewerViewedState: "DISMISSED" },
            { path: "src/c.ts", viewerViewedState: "UNVIEWED" },
          ],
          pageInfo: { hasNextPage: false, endCursor: null },
        },
      },
    });
  }
  if (query.includes("query PullRequestSubject")) {
    const id = `PR_${number}`;
    return json({
      data: {
        repository: { pullRequest: { id } },
        node: {
          __typename: "PullRequestReviewThread",
          id: variables.subjectId,
          threadPullRequest: { id },
        },
      },
    });
  }
  if (query.includes("resolveReviewThread") || query.includes("unresolveReviewThread")) {
    if (Object.values(variables).includes("T9"))
      return graphQlError("Could not resolve to a node.");
    const resolved = !query.includes("unresolveReviewThread");
    const mutation = resolved ? "resolveReviewThread" : "unresolveReviewThread";
    return json({ data: { [mutation]: { thread: { isResolved: resolved } } } });
  }
  if (query.includes("viewerPermission")) {
    const mayWrite = number !== 8;
    return pullData({
      mergeCommitAllowed: true,
      squashMergeAllowed: true,
      rebaseMergeAllowed: true,
      autoMergeAllowed: false,
      viewerPermission: mayWrite ? "WRITE" : "READ",
      pullRequest: { viewerCanUpdate: mayWrite, viewerDidAuthor: false, headRepository: null },
    });
  }
  return undefined;
}

function rest(path, diff) {
  if (path === "user") return json({ id: 1, login: "octocat" });
  if (path === "repos/acme/web/stacks?pull_request=7") return json([stack]);
  if (path === "repos/acme/web/stacks?pull_request=8") return json([]);
  if (path === "repos/acme/web/stacks?pull_request=9")
    return json({ message: "Validation Failed" }, 422);
  if (path === "repos/acme/web/stacks/3") return json(stack);
  if (path.startsWith("repos/acme/web/pulls/9")) return notFound;
  if (path.startsWith("repos/acme/web/pulls/7")) {
    if (diff) return text(DIFF);
    if (path === "repos/acme/web/pulls/7") return json({ base: { sha: OLD }, head: { sha: NEW } });
  }
  if (path.startsWith("repos/acme/web/compare/")) return json({ merge_base_commit: { sha: OLD } });
  if (path === `repos/acme/web/contents/src/a.ts?ref=${OLD}`) return text("one\n");
  if (path === `repos/acme/web/contents/src/a.ts?ref=${NEW}`) return text("two\n");
  if (path === `repos/acme/web/contents/src/b.ts?ref=${NEW}`) return text("new\n");
  return undefined;
}

const root = NodeFS.mkdtempSync(NodePath.join(NodeOS.tmpdir(), "pr-golden-"));
const socket = NodePath.join(root, "gh.sock");
/** Every exchange of the fake, under the method that was being asked. */
const exchanges = [];
const unanswered = [];
let asking = "startup";

const fake = NodeHttp.createServer((request, response) => {
  const chunks = [];
  request.on("data", (chunk) => chunks.push(chunk));
  request.on("end", () => {
    const path = request.url.replace(/^\//, "");
    const diff = (request.headers.accept ?? "").includes("diff");
    const body = chunks.length === 0 ? null : JSON.parse(Buffer.concat(chunks).toString());
    const found = path === "graphql" ? graphQl(body.query, body.variables ?? {}) : rest(path, diff);
    if (found === undefined) unanswered.push({ asking, path, diff, body });
    const answer = found ?? notFound;
    exchanges.push({
      asking,
      method: request.method,
      path,
      ...(diff ? { diff } : {}),
      body,
      answer,
    });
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
for (const folder of [bins, workspace, home, base]) NodeFS.mkdirSync(folder);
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
// The server asks a login shell for PATH, which would put an installed `gh` before the fake one.
NodeFS.writeFileSync(NodePath.join(home, ".profile"), `export PATH='${bins}':"$PATH"\n`);
const env = {
  HOME: home,
  PATH: `${bins}:${NodePath.dirname(process.execPath)}:/usr/bin:/bin`,
  SHELL: "/bin/sh",
  TMPDIR: NodeOS.tmpdir(),
};
// Nothing but this machine may be reached: a request the fake misses must not get to GitHub.
const profile = NodePath.join(root, "only-this-machine.sb");
NodeFS.writeFileSync(
  profile,
  `(version 1)
(allow default)
(deny process-exec (regex #"^/(opt/homebrew|usr/local)/.*/gh$"))
(deny network-outbound)
(allow network-outbound (remote ip "localhost:*"))
(allow network-outbound (remote unix-socket))
(allow process-exec (literal "/bin/ps") (with no-sandbox))
`,
);
const run = (args, cwd = repository) =>
  NodeChildProcess.execFileSync(args[0], args.slice(1), { cwd, env, encoding: "utf8" });
run(["git", "init", "--quiet"], workspace);
run(["git", "remote", "add", "origin", "https://github.com/acme/web.git"], workspace);

let server;
try {
  await new Promise((resolve) => fake.listen(socket, resolve));
  run([process.execPath, bin, "project", "add", workspace, "--title", "Web", "--base-dir", base]);
  const port = await free();
  server = NodeChildProcess.spawn(
    "/usr/bin/sandbox-exec",
    ["-f", profile, process.execPath, bin, "--base-dir", base, "--port", `${port}`, "--no-browser"],
    // Not the repository: the server may add its own folder as a project.
    { cwd: workspace, env, stdio: ["ignore", "pipe", "pipe"] },
  );
  const log = NodeFS.createWriteStream(NodePath.join(root, "server.log"));
  server.stdout.pipe(log);
  server.stderr.pipe(log);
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
      .replaceAll(root, "<ROOT>");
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
