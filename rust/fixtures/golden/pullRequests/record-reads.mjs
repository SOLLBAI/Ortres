// Records Node's answers to the `cases.json` of the methods below, from one throwaway server over
// `github-reads.mjs`. `only-this-machine.mjs` keeps it off the network, on every system.
// Run from the repository root:
// node rust/fixtures/golden/pullRequests/record-reads.mjs [root of the checkout to record]
import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodeHttp from "node:http";
import * as NodeNet from "node:net";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import * as NodeSqlite from "node:sqlite";
import * as NodeURL from "node:url";

import { graphQl, rest } from "./github-reads.mjs";

/** In the order recorded: a later method is answered from what earlier ones left held. */
const METHODS = [
  "activity",
  "changeBreakdown",
  "checks",
  "detail",
  "labelCandidates",
  "preview",
  "reviewerCandidates",
  "summary",
  "threadComments",
  "routing",
  "routingIdentity",
  "filterOptions",
  "list",
  "listStats",
];
// oxlint-disable-next-line t3code/no-global-process-runtime -- A standalone script has no Effect runtime.
const windows = process.platform === "win32";
const golden = NodePath.resolve(import.meta.dirname, "..");
const repository = NodePath.resolve(process.argv[2] ?? NodePath.resolve(golden, "../../.."));
const bin = NodePath.join(repository, "apps/server/src/bin.ts");

const root = NodeFS.realpathSync.native(
  NodeFS.mkdtempSync(NodePath.join(process.env.RECORD_IN ?? NodeOS.tmpdir(), "pr-reads-")),
);
const socket = windows ? `\\\\.\\pipe\\${NodePath.basename(root)}` : NodePath.join(root, "gh.sock");
const exchanges = [];
const unanswered = [];
let asking = "startup";

const fake = NodeHttp.createServer((request, response) => {
  const chunks = [];
  request.on("data", (chunk) => chunks.push(chunk));
  request.on("end", () => {
    const path = request.url.replace(/^\//, "");
    const body = chunks.length === 0 ? null : JSON.parse(Buffer.concat(chunks).toString());
    let found;
    try {
      found = path === "graphql" ? graphQl(body.query, body.variables ?? {}) : rest(path);
    } catch (error) {
      unanswered.push({ asking, path, error: error.message });
    }
    if (found === undefined) unanswered.push({ asking, path });
    const answer = {
      status: found === undefined ? 404 : 200,
      body: JSON.stringify(found ?? { message: "Not Found" }),
    };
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

const folders = Object.fromEntries(
  ["bin", "web", "api", "home", "base"].map((name) => [name, NodePath.join(root, name)]),
);
for (const folder of Object.values(folders)) NodeFS.mkdirSync(folder);
if (windows) {
  NodeFS.writeFileSync(
    NodePath.join(folders.bin, "gh.cmd"),
    [
      "@echo off",
      'if "%~1 %~2"=="auth token" (echo gho_fake& exit /b 0)',
      `if "%~3"=="http_unix_socket" (echo ${socket}& exit /b 0)`,
      "exit /b 1",
      "",
    ].join("\r\n"),
  );
} else {
  NodeFS.writeFileSync(
    NodePath.join(folders.bin, "gh"),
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
  NodeFS.writeFileSync(
    NodePath.join(folders.home, ".profile"),
    `export PATH='${folders.bin}':"$PATH"\n`,
  );
}
const guard = NodeURL.pathToFileURL(NodePath.join(import.meta.dirname, "only-this-machine.mjs"));
const git = windows ? [NodePath.join(process.env.ProgramFiles, "Git", "cmd")] : [];
const system = windows
  ? [
      NodePath.join(process.env.SystemRoot, "System32"),
      NodePath.join(process.env.SystemRoot, "System32", "WindowsPowerShell", "v1.0"),
    ]
  : ["/usr/bin", "/bin"];
const env = {
  ...(windows
    ? {
        SystemRoot: process.env.SystemRoot,
        SystemDrive: process.env.SystemDrive,
        ComSpec: process.env.ComSpec,
        PATHEXT: ".COM;.EXE;.BAT;.CMD",
        USERPROFILE: folders.home,
        APPDATA: NodePath.join(folders.home, "AppData", "Roaming"),
        LOCALAPPDATA: NodePath.join(folders.home, "AppData", "Local"),
        TEMP: root,
        TMP: root,
      }
    : { SHELL: "/bin/sh", TMPDIR: NodeOS.tmpdir() }),
  HOME: folders.home,
  GH_CONFIG_DIR: folders.home,
  GIT_CONFIG_GLOBAL: NodePath.join(folders.home, ".gitconfig"),
  NODE_OPTIONS: `--import=${guard.href}`,
  RECORDING_BIN: folders.bin,
  PATH: [folders.bin, NodePath.dirname(process.execPath), ...git, ...system].join(
    NodePath.delimiter,
  ),
};
const run = (args, cwd = repository) =>
  NodeChildProcess.execFileSync(args[0], args.slice(1), { cwd, env, encoding: "utf8" });
const gitProgram = windows ? NodePath.join(git[0], "git.exe") : "git";
for (const name of ["web", "api"]) {
  run([gitProgram, "init", "--quiet"], folders[name]);
  run(
    [gitProgram, "remote", "add", "origin", `https://github.com/acme/${name}.git`],
    folders[name],
  );
}

let server;
try {
  await new Promise((resolve) => fake.listen(socket, resolve));
  const node = (...args) => run([process.execPath, bin, ...args, "--base-dir", folders.base]);
  node("project", "add", folders.web, "--title", "Web");
  node("project", "add", folders.api, "--title", "Api");
  const port = await free();
  server = NodeChildProcess.spawn(
    process.execPath,
    [bin, "--base-dir", folders.base, "--port", `${port}`, "--no-browser"],
    // Not the repository: the server may add its own folder as a project.
    { cwd: folders.web, env, stdio: ["ignore", "pipe", "pipe"] },
  );
  const log = NodeFS.createWriteStream(NodePath.join(root, "server.log"));
  server.stdout.pipe(log);
  server.stderr.pipe(log);
  const url = `http://127.0.0.1:${port}`;
  const answers = () =>
    fetch(url).then(
      () => true,
      () => false,
    );
  for (let tries = 0; !(await answers()); tries++) {
    if (tries > 900 || server.exitCode !== null) throw new Error("The server did not start.");
    await new Promise((resolve) => setTimeout(resolve, 200));
  }
  const token = NodePath.join(root, "token");
  NodeFS.writeFileSync(token, node("auth", "session", "issue", "--token-only"));
  const database = new NodeSqlite.DatabaseSync(
    NodePath.join(folders.base, "userdata", "statev2.sqlite"),
    { readOnly: true },
  );
  const idOf = (title) =>
    database.prepare("SELECT project_id FROM projection_projects WHERE title = ?").get(title)
      .project_id;
  const ids = { p1: idOf("Web"), p2: idOf("Api") };
  database.close();

  /** No project's own id or folder stays in a recording. */
  const plain = (text) => {
    const escaped = (path) => JSON.stringify(path).slice(1, -1);
    let kept = text;
    for (const [name, id] of Object.entries(ids)) kept = kept.replaceAll(id, name);
    for (const name of ["web", "api"])
      kept = kept.replaceAll(escaped(folders[name]), `<ROOT>/${name}`);
    return kept.replaceAll(escaped(root), "<ROOT>");
  };
  for (const method of METHODS) {
    const folder = NodePath.join(golden, `pullRequests.${method}`);
    let cases = NodeFS.readFileSync(NodePath.join(folder, "cases.json"), "utf8");
    for (const [name, id] of Object.entries(ids))
      cases = cases.replaceAll(`"${name}"`, JSON.stringify(id));
    asking = method;
    const sent = NodePath.join(root, "cases.json");
    const out = NodePath.join(root, "out.ndjson");
    NodeFS.writeFileSync(sent, cases);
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
    const code = await new Promise((resolve) => client.once("exit", resolve));
    if (code !== 0) throw new Error(`The client of ${method} ended with ${code}.`);
    NodeFS.writeFileSync(
      NodePath.join(folder, "node.ndjson"),
      plain(NodeFS.readFileSync(out, "utf8")),
    );
    const host = exchanges
      .filter((exchange) => exchange.asking === method)
      .map(({ asking: _, ...exchange }) => exchange);
    NodeFS.writeFileSync(
      NodePath.join(folder, "host.json"),
      plain(`${JSON.stringify(host, null, 2)}\n`),
    );
  }
  if (unanswered.length > 0) console.log("UNANSWERED", JSON.stringify(unanswered, null, 2));
  console.log("startup requests", exchanges.filter((one) => one.asking === "startup").length);
} finally {
  if (server && server.exitCode === null) {
    const gone = new Promise((resolve) => server.once("exit", resolve));
    server.kill();
    await gone;
  }
  fake.close();
  fake.closeAllConnections();
  if (process.env.KEEP) console.log(root);
  else NodeFS.rmSync(root, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
}
