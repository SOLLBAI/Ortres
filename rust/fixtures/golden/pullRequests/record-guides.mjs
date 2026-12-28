// Records Node's answers to the `cases.json` of `reviewGuide` and `generateReviewGuide`, from one
// throwaway server over `github-reads.mjs` and a fake `claude`. `only-this-machine.mjs` keeps it off
// the network. The remote of the project is a local repository made from `repository.fast-import`.
// Run from the repository root:
// node rust/fixtures/golden/pullRequests/record-guides.mjs [root of the checkout to record]
import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodeHttp from "node:http";
import * as NodeNet from "node:net";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import * as NodeSqlite from "node:sqlite";
import * as NodeURL from "node:url";

import { graphQl, rest } from "./github-reads.mjs";

// oxlint-disable-next-line t3code/no-global-process-runtime -- A standalone script has no Effect runtime.
const windows = process.platform === "win32";
const golden = NodePath.resolve(import.meta.dirname, "..");
const repository = NodePath.resolve(process.argv[2] ?? NodePath.resolve(golden, "../../.."));
const bin = NodePath.join(repository, "apps/server/src/bin.ts");
const of = (method, file) => NodePath.join(golden, `pullRequests.${method}`, file);

const root = NodeFS.realpathSync.native(
  NodeFS.mkdtempSync(NodePath.join(process.env.RECORD_IN ?? NodeOS.tmpdir(), "pr-guides-")),
);
const socket = windows ? `\\\\.\\pipe\\${NodePath.basename(root)}` : NodePath.join(root, "gh.sock");
/** The heads GitHub reports: the branch in the local repository, and one no host should send. */
const heads = { 12: "not-a-commit" };
const exchanges = [];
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
      console.log("UNANSWERED", path, error.message);
    }
    if (found === undefined) console.log("UNANSWERED", path);
    const head = heads[body?.variables?.number];
    const text = JSON.stringify(found ?? { message: "Not Found" });
    const answer = {
      status: found === undefined ? 404 : 200,
      body: head ? text.replaceAll(/"headRefOid":"[^"]*"/g, `"headRefOid":"${head}"`) : text,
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
const until = async (what, done) => {
  for (let tries = 0; !(await done()); tries++) {
    if (tries > 300) throw new Error(`Waited too long for ${what}.`);
    await new Promise((resolve) => setTimeout(resolve, 200));
  }
};

const folders = Object.fromEntries(
  ["bin", "web", "remote", "home", "base"].map((name) => [name, NodePath.join(root, name)]),
);
for (const folder of Object.values(folders)) NodeFS.mkdirSync(folder);
const prompt = NodePath.join(folders.bin, "prompt.txt");
const claude = NodePath.join(folders.bin, "claude.mjs");
NodeFS.writeFileSync(
  claude,
  `import * as NodeFS from "node:fs";
if (process.argv.includes("--version")) console.log("9.9.9 (Claude Code)");
else if (process.argv.includes("--json-schema")) {
  NodeFS.writeFileSync(${JSON.stringify(prompt)}, NodeFS.readFileSync(0));
  const structured_output = JSON.parse(NodeFS.readFileSync(${JSON.stringify(of("generateReviewGuide", "model.json"))}));
  console.log(JSON.stringify({ type: "result", structured_output }));
} else process.exit(1);
`,
);
if (windows) {
  const command = (name, lines) =>
    NodeFS.writeFileSync(
      NodePath.join(folders.bin, `${name}.cmd`),
      ["@echo off", ...lines, ""].join("\r\n"),
    );
  command("gh", [
    'if "%~1 %~2"=="auth token" (echo gho_fake& exit /b 0)',
    `if "%~3"=="http_unix_socket" (echo ${socket}& exit /b 0)`,
    "exit /b 1",
  ]);
  command("claude", [`"${process.execPath}" "${claude}" %*`]);
} else {
  const command = (name, lines) =>
    NodeFS.writeFileSync(NodePath.join(folders.bin, name), `#!/bin/sh\n${lines}\n`, {
      mode: 0o755,
    });
  command(
    "gh",
    `case "$1 $2 $3" in
  "auth token "*) echo gho_fake ;;
  "config get http_unix_socket") echo '${socket}' ;;
  *) exit 1 ;;
esac`,
  );
  command("claude", `exec '${process.execPath}' '${claude}' "$@"`);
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
const run = (args, cwd = repository, input = undefined) =>
  NodeChildProcess.execFileSync(args[0], args.slice(1), { cwd, env, input, encoding: "utf8" });
const gitProgram = windows ? NodePath.join(git[0], "git.exe") : "git";
const url = "https://github.com/acme/web.git";
run([gitProgram, "init", "--quiet", "--bare"], folders.remote);
run(
  [gitProgram, "fast-import", "--quiet"],
  folders.remote,
  NodeFS.readFileSync(of("generateReviewGuide", "repository.fast-import")),
);
heads[7] = run([gitProgram, "rev-parse", "feature-7"], folders.remote).trim();
run([gitProgram, "init", "--quiet"], folders.web);
run([gitProgram, "remote", "add", "origin", url], folders.web);
run(
  [gitProgram, "config", `url.${folders.remote.replaceAll("\\", "/")}.insteadOf`, url],
  folders.web,
);

let server;
try {
  await new Promise((resolve) => fake.listen(socket, resolve));
  const node = (...args) => run([process.execPath, bin, ...args, "--base-dir", folders.base]);
  node("project", "add", folders.web, "--title", "Web");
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
  const address = `http://127.0.0.1:${port}`;
  await until("the server", () => {
    if (server.exitCode !== null) throw new Error("The server did not start.");
    return fetch(address).then(
      () => true,
      () => false,
    );
  });
  const token = NodePath.join(root, "token");
  NodeFS.writeFileSync(token, node("auth", "session", "issue", "--token-only"));
  const query = (sql) => {
    const database = new NodeSqlite.DatabaseSync(
      NodePath.join(folders.base, "userdata", "statev2.sqlite"),
      { readOnly: true },
    );
    try {
      return database.prepare(sql).get();
    } finally {
      database.close();
    }
  };
  const project = query("SELECT project_id FROM projection_projects WHERE title = 'Web'");

  /** No project's own id or folder stays in a recording. */
  const plain = (text) => {
    const escaped = (path) => JSON.stringify(path).slice(1, -1);
    return text.replaceAll(project.project_id, "p1").replaceAll(escaped(root), "<ROOT>");
  };
  /** The answers, one line a case. */
  const ask = async (cases) => {
    const sent = NodePath.join(root, "cases.json");
    const out = NodePath.join(root, "out.ndjson");
    NodeFS.writeFileSync(
      sent,
      JSON.stringify(cases).replaceAll('"p1"', JSON.stringify(project.project_id)),
    );
    const client = NodeChildProcess.spawn(
      process.execPath,
      [
        "scripts/rust-rpc-golden.ts",
        "--url",
        address,
        "--token-file",
        token,
        "--cases",
        sent,
      ].concat(["--out", out]),
      { cwd: NodePath.join(repository, "apps/server"), env, stdio: "inherit" },
    );
    const code = await new Promise((resolve) => client.once("exit", resolve));
    if (code !== 0) throw new Error(`The client ended with ${code}.`);
    return plain(NodeFS.readFileSync(out, "utf8"));
  };
  const casesOf = (method) => JSON.parse(NodeFS.readFileSync(of(method, "cases.json"), "utf8"));
  const gets = casesOf("reviewGuide");
  const generates = casesOf("generateReviewGuide");

  asking = "reviewGuide";
  let got = await ask(gets.slice(0, 3));
  asking = "generateReviewGuide";
  let generated = await ask(generates.slice(0, 1));
  await ask([
    {
      name: "guides on",
      method: "server.updateSettings",
      payload: {
        patch: {
          providerInstances: { claudeAgent: { driver: "claudeAgent", enabled: true, config: {} } },
          reviewGuidesEnabled: true,
          reviewGuideInstructions: "Mind the memory.",
          reviewGuideModelSelection: { instanceId: "claudeAgent", model: "claude-haiku-4-5" },
        },
      },
    },
  ]);
  // The provider just turned on is probed first; until then no model can be chosen.
  await new Promise((resolve) => setTimeout(resolve, 15_000));
  generated += await ask(generates.slice(1));
  await until("the guide", () => query("SELECT 1 FROM pull_request_review_guides") !== undefined);
  // The run is over only once its checkout is gone and it is forgotten.
  await new Promise((resolve) => setTimeout(resolve, 3000));
  asking = "reviewGuide";
  got += await ask(gets.slice(3));

  NodeFS.writeFileSync(of("reviewGuide", "node.ndjson"), got);
  NodeFS.writeFileSync(of("generateReviewGuide", "node.ndjson"), generated);
  NodeFS.writeFileSync(
    of("generateReviewGuide", "prompt.txt"),
    plain(NodeFS.readFileSync(prompt, "utf8")),
  );
  for (const method of ["reviewGuide", "generateReviewGuide"]) {
    const host = exchanges
      .filter((exchange) => exchange.asking === method)
      .map(({ asking: _, ...exchange }) => exchange);
    NodeFS.writeFileSync(of(method, "host.json"), plain(`${JSON.stringify(host, null, 2)}\n`));
  }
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
