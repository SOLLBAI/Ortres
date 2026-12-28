// Records Node's answers for `invalidate`, `reportState`, `setFilesViewed` and the two refresh
// streams, from a throwaway server over a fake GitHub. Runs on Windows, where `record.mjs` cannot:
// instead of a sandbox, `only-this-machine.mjs` refuses every connection that leaves this machine.
// Run from the repository root: node rust/fixtures/golden/pullRequests/record-live.mjs
// `ORTRES_SOURCE` names another checkout to take the server from.
import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodeHttp from "node:http";
import * as NodeNet from "node:net";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import * as NodeSqlite from "node:sqlite";
import * as NodeURL from "node:url";

const golden = NodePath.resolve(import.meta.dirname, "..");
const source = process.env.ORTRES_SOURCE ?? NodePath.resolve(golden, "../../..");
const bin = NodePath.join(source, "apps/server/src/bin.ts");

const json = (body, status = 200) => ({ status, body: JSON.stringify(body) });
const notFound = json({ message: "Not Found" }, 404);

/** Pull request 7 answers and 9 is one the host does not find. */
function graphQl(query, variables) {
  if (query.includes("markFileAsViewed") || query.includes("unmarkFileAsViewed")) {
    const data = {};
    for (const [, alias, mutation] of query.matchAll(/(\w+):\s*((?:un)?markFileAsViewed)\b/g))
      data[alias] = { pullRequest: { id: "PR_7" }, clientMutationId: null };
    return json({ data });
  }
  const number = variables.number ?? variables._0_number;
  if (query.includes("pullRequest(") && /\bid\b/.test(query) && query.length < 600) {
    if (number === 9)
      return json({
        errors: [{ message: "Could not resolve to a PullRequest with the number of 9." }],
      });
    return json({ data: { repository: { pullRequest: { id: `PR_${number}` } } } });
  }
  return undefined;
}

const root = NodeFS.mkdtempSync(NodePath.join(NodeOS.tmpdir(), "pr-live-golden-"));
const socket =
  process.platform === "win32"
    ? `\\\\.\\pipe\\${NodePath.basename(root)}`
    : NodePath.join(root, "gh.sock");
const exchanges = [];
const unanswered = [];
let asking = "startup";

const fake = NodeHttp.createServer((request, response) => {
  const chunks = [];
  request.on("data", (chunk) => chunks.push(chunk));
  request.on("end", () => {
    const path = request.url.replace(/^\//, "");
    const body = chunks.length === 0 ? null : JSON.parse(Buffer.concat(chunks).toString());
    const found =
      path === "graphql"
        ? graphQl(body.query, body.variables ?? {})
        : path === "user"
          ? json({ id: 1, login: "octocat" })
          : undefined;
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
for (const folder of [bins, workspace, home, base]) NodeFS.mkdirSync(folder);
NodeFS.writeFileSync(
  NodePath.join(bins, "gh.mjs"),
  `const [a, b, c] = process.argv.slice(2);
if (a === "auth" && b === "token") console.log("gho_fake");
else if (a === "config" && b === "get" && c === "http_unix_socket") console.log(${JSON.stringify(socket)});
else process.exit(1);
`,
);
NodeFS.writeFileSync(
  NodePath.join(bins, "gh.cmd"),
  `@"${process.execPath}" "%~dp0gh.mjs" %*\r\n`,
);
const guard = NodePath.join(root, "only-this-machine.mjs");
NodeFS.writeFileSync(
  guard,
  `import * as NodeModule from "node:module";
import NodeNet from "node:net";
import NodeChildProcess from "node:child_process";
const connect = NodeNet.Socket.prototype.connect;
NodeNet.Socket.prototype.connect = function (...args) {
  const options = Array.isArray(args[0]) ? args[0][0] : args[0];
  const local =
    typeof options !== "object" ||
    options.path !== undefined ||
    ["localhost", "127.0.0.1", "::1", undefined].includes(options.host);
  if (local) return connect.apply(this, args);
  process.nextTick(() => this.destroy(new Error("refused: " + options.host)));
  return this;
};
const spawn = NodeChildProcess.spawn;
NodeChildProcess.spawn = function (command, ...rest) {
  if (/GitHub CLI/i.test(String(command))) throw new Error("refused: the installed gh");
  return spawn.call(this, command, ...rest);
};
NodeModule.syncBuiltinESMExports();
`,
);
const kept = ["SystemRoot", "SystemDrive", "ComSpec", "PATHEXT", "windir", "TEMP", "TMP"];
const git = NodeChildProcess.execFileSync(process.platform === "win32" ? "where" : "which", [
  "git",
])
  .toString()
  .split(/\r?\n/)[0];
const env = {
  ...Object.fromEntries(kept.flatMap((key) => (process.env[key] ? [[key, process.env[key]]] : []))),
  HOME: home,
  USERPROFILE: home,
  APPDATA: NodePath.join(home, "AppData", "Roaming"),
  LOCALAPPDATA: NodePath.join(home, "AppData", "Local"),
  GH_CONFIG_DIR: NodePath.join(home, "gh"),
  GIT_CONFIG_NOSYSTEM: "1",
  // Programs the server starts are not guarded; this keeps the ones that honour it in too.
  HTTPS_PROXY: "http://127.0.0.1:9",
  HTTP_PROXY: "http://127.0.0.1:9",
  NO_PROXY: "localhost,127.0.0.1",
  PATH: [
    bins,
    NodePath.dirname(process.execPath),
    NodePath.dirname(git),
    ...(process.platform === "win32"
      ? [NodePath.join(process.env.SystemRoot, "System32"), process.env.SystemRoot]
      : ["/usr/bin", "/bin"]),
  ].join(NodePath.delimiter),
};
const serverEnv = { ...env, NODE_OPTIONS: `--import=${NodeURL.pathToFileURL(guard).href}` };
const run = (args, cwd = source) =>
  NodeChildProcess.execFileSync(args[0], args.slice(1), { cwd, env: serverEnv, encoding: "utf8" });

let server;
try {
  run([git, "init", "--quiet"], workspace);
  run([git, "remote", "add", "origin", "https://github.com/acme/web.git"], workspace);
  await new Promise((resolve) => fake.listen(socket, resolve));
  run([process.execPath, bin, "project", "add", workspace, "--title", "Web", "--base-dir", base]);
  const port = await free();
  server = NodeChildProcess.spawn(
    process.execPath,
    [bin, "--base-dir", base, "--port", `${port}`, "--no-browser"],
    { cwd: workspace, env: serverEnv, stdio: ["ignore", "pipe", "pipe"] },
  );
  const log = NodeFS.createWriteStream(NodePath.join(root, "server.log"));
  server.stdout.pipe(log);
  server.stderr.pipe(log);
  const url = `http://127.0.0.1:${port}`;
  for (let tries = 0; ; tries++) {
    const up = await fetch(url).then(
      () => true,
      () => false,
    );
    if (up) break;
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

  let asks = 0;
  /** The recorded lines of these cases, in one connection. */
  const ask = async (cases) => {
    const sent = NodePath.join(root, `cases-${++asks}.json`);
    const out = NodePath.join(root, `out-${asks}.ndjson`);
    NodeFS.writeFileSync(sent, JSON.stringify(cases).replaceAll('"p1"', JSON.stringify(projectId)));
    const args = ["--url", url, "--token-file", token, "--cases", sent, "--out", out];
    await new Promise((resolve, reject) => {
      const client = NodeChildProcess.spawn(
        process.execPath,
        ["scripts/rust-rpc-golden.ts", ...args],
        { cwd: NodePath.join(source, "apps/server"), env, stdio: "inherit" },
      );
      client.on("exit", (code) => (code === 0 ? resolve() : reject(new Error(`client ${code}`))));
    });
    return NodeFS.readFileSync(out, "utf8")
      .replaceAll(projectId, "p1")
      .replaceAll(JSON.stringify(root).slice(1, -1), "<ROOT>");
  };
  const folderOf = (method) => NodePath.join(golden, `pullRequests.${method}`);
  const casesOf = (method) =>
    JSON.parse(NodeFS.readFileSync(NodePath.join(folderOf(method), "cases.json"), "utf8"));

  for (const method of ["reportState", "invalidate", "setFilesViewed"]) {
    asking = method;
    const answers = await ask(casesOf(method));
    NodeFS.writeFileSync(NodePath.join(folderOf(method), "node.ndjson"), answers);
    if (method !== "setFilesViewed") continue;
    const host = exchanges
      .filter((exchange) => exchange.asking === method)
      .map(({ asking: _, ...exchange }) => exchange);
    NodeFS.writeFileSync(
      NodePath.join(folderOf(method), "host.json"),
      `${JSON.stringify(host, null, 2)}\n`,
    );
  }

  const times = (count, make) => Array.from({ length: count }, (_, index) => make(index));
  const dispatch = (name, command) => ({
    name,
    method: "orchestration.dispatchCommand",
    payload: { commandId: `golden-${name}`, threadId: "golden-thread", ...command },
  });
  const triggers = {
    subscribeRefreshes: times(25, (index) => ({
      name: `invalidate-${index}`,
      method: "pullRequests.invalidate",
      payload: {},
    })),
    subscribeLinkedThreadRefreshes: [
      dispatch("create", {
        type: "thread.create",
        createdBy: "user",
        creationSource: "web",
        projectId: "p1",
        title: "Linked",
        modelSelection: { instanceId: "codex", model: "gpt-5" },
        runtimeMode: "full-access",
        interactionMode: "default",
        branch: null,
        worktreePath: null,
      }),
      ...times(25, (index) =>
        dispatch(`link-${index}`, {
          type: "thread.pull-request.link",
          host: "github.com",
          repository: "acme/web",
          number: 100 + index,
          url: `https://github.com/acme/web/pull/${100 + index}`,
          source: "manual",
        }),
      ),
    ],
  };
  for (const [method, cases] of Object.entries(triggers)) {
    asking = method;
    const following = ask(casesOf(method));
    // Long enough for the stream to be open; an early trigger only shifts the first number.
    await new Promise((resolve) => setTimeout(resolve, 8_000));
    const triggered = await ask(cases);
    if (triggered.includes('"err"')) throw new Error(`A trigger of ${method} failed: ${triggered}`);
    NodeFS.writeFileSync(NodePath.join(folderOf(method), "node.ndjson"), await following);
  }
  // The reactor reads the pull requests linked for the last stream, which need no answer.
  for (const { asking: during, path, body } of unanswered)
    if (during !== "subscribeLinkedThreadRefreshes")
      console.log("UNANSWERED", during, path, body?.query?.slice(0, 200) ?? "");
} finally {
  if (server && server.exitCode === null) {
    const gone = new Promise((resolve) => server.once("exit", resolve));
    server.kill();
    await gone;
  }
  fake.close();
  fake.closeAllConnections();
  if (process.env.KEEP) console.log(root);
  else NodeFS.rmSync(root, { recursive: true, force: true, maxRetries: 10, retryDelay: 500 });
}
