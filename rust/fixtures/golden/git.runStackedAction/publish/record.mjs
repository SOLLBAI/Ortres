// Records `node.ndjson` of the cases beside it, or of those in the folder [cases]:
// node record.mjs <checkout with packages> <empty folder> <port> [cases].
// The empty folder is the server's home and base directory. `glab`, `ssh` and `codex` are fakes,
// the last writing every text; a `state.sh` beside the cases tells what each of them left.
import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import { closeWorld, keepClosed } from "../../../../tools/scenarios/closed-world.mjs";

const [checkout, folder, port, named = "."] = process.argv.slice(2);
const here = NodePath.resolve(import.meta.dirname, named);
const isWindows = NodePath.sep === "\\";
const root = NodePath.resolve(folder).replaceAll("\\", "/");
const server = NodePath.join(checkout, "apps/server");
const run = (command, args, options = {}) =>
  NodeChildProcess.execFileSync(command, args, { encoding: "utf8", ...options });

run("sh", [`${here.replaceAll("\\", "/")}/repos.sh`, root], { stdio: "inherit" });
NodeFS.writeFileSync(
  `${root}/bin/codex.cjs`,
  `const at = process.argv.indexOf("--output-last-message");
if (process.argv.includes("--version")) console.log("codex-cli 0.200.0");
else if (process.argv.includes("mcp")) console.log("[]");
else if (at < 0) process.exit(1);
else {
  let prompt = "";
  process.stdin.setEncoding("utf8").on("data", (text) => { prompt += text; }).on("end", () => {
    const fs = require("node:fs");
    fs.appendFileSync(${JSON.stringify(`${root}/prompts.ndjson`)}, JSON.stringify(prompt) + "\\n");
    if (prompt.includes("broken.txt")) {
      console.error("the model is down");
      process.exit(1);
    }
    fs.writeFileSync(process.argv[at + 1], JSON.stringify({
      title: "Add the change", subject: "Write the change.", body: "What it does.", branch: "Feature/New Thing",
    }));
  });
}
`,
);
if (isWindows) {
  NodeFS.writeFileSync(`${root}/bin/glab.cmd`, `@sh "%~dp0glab" %*\r\n`);
  NodeFS.writeFileSync(`${root}/bin/codex.cmd`, `@node "%~dp0codex.cjs" %*\r\n`);
} else {
  NodeFS.writeFileSync(`${root}/bin/codex`, `#!/bin/sh\nexec node "${root}/bin/codex.cjs" "$@"\n`);
  NodeFS.chmodSync(`${root}/bin/codex`, 0o755);
}

const home = `${root}/home`;
const base = `${root}/base`;
NodeFS.mkdirSync(home);
NodeFS.mkdirSync(`${base}/userdata`, { recursive: true });
NodeFS.writeFileSync(
  `${base}/userdata/settings.json`,
  JSON.stringify({ providerInstances: { codex: { driver: "codex", enabled: true } } }),
);
const which = (name) =>
  NodePath.dirname(
    run(isWindows ? "where" : "which", [name])
      .split(/\r?\n/)[0]
      .trim(),
  );
const system = isWindows ? ["C:/Windows/System32", "C:/Windows"] : ["/usr/bin", "/bin"];
closeWorld();
const given = {
  PATH: [
    `${root}/bin`,
    which("git"),
    which("sh"),
    NodePath.dirname(process.execPath),
    ...system,
  ].join(NodePath.delimiter),
  HOME: home,
  USERPROFILE: home,
  APPDATA: `${home}/appdata`,
  LOCALAPPDATA: `${home}/localappdata`,
  TEMP: process.env.TEMP ?? "/tmp",
  TMP: process.env.TMP ?? "/tmp",
  SystemRoot: process.env.SystemRoot ?? "",
  ComSpec: process.env.ComSpec ?? "",
  PATHEXT: process.env.PATHEXT ?? "",
  GIT_CONFIG_NOSYSTEM: "1",
  GIT_CONFIG_GLOBAL: NodePath.join(home, "gitconfig"),
};
NodeFS.writeFileSync(given.GIT_CONFIG_GLOBAL, "");
const environment = keepClosed(given, { own: [root] });
const node = (args, options) =>
  NodeChildProcess.spawn(process.execPath, args, { cwd: server, env: environment, ...options });
const started = node(["src/bin.ts", "--base-dir", base, "--port", port, "--no-browser"], {
  stdio: ["ignore", NodeFS.openSync(`${root}/server.log`, "w"), "inherit"],
});
try {
  const url = `http://127.0.0.1:${port}`;
  for (let tries = 0; ; tries += 1) {
    const up = await fetch(url).then(
      () => true,
      () => false,
    );
    if (up) break;
    if (tries > 120) throw new Error("the server did not start");
    await new Promise((resolve) => setTimeout(resolve, 1000));
  }
  const issue = ["src/bin.ts", "auth", "session", "issue", "--base-dir", base, "--token-only"];
  const token = run(process.execPath, issue, { cwd: server, env: environment }).trim();
  const reply = await fetch(`${url}/api/auth/websocket-ticket/rpc`, {
    method: "POST",
    headers: { authorization: `Bearer ${token.split("\n").at(-1).trim()}` },
  });
  const { ticket } = await reply.json();
  const socket = new WebSocket(
    `ws://127.0.0.1:${port}/ws?orchestrationProtocol=2&wsTicket=${encodeURIComponent(ticket)}`,
  );
  await new Promise((resolve, reject) => {
    socket.addEventListener("open", resolve);
    socket.addEventListener("error", reject);
  });
  let id = 0;
  const call = (tag, payload) =>
    new Promise((resolve) => {
      const requestId = String(++id);
      const chunks = [];
      const hear = (event) => {
        for (const line of String(event.data).split("\n").filter(Boolean)) {
          const message = JSON.parse(line);
          if (message._tag === "Ping") socket.send(JSON.stringify({ _tag: "Pong" }));
          if (message.requestId !== requestId) continue;
          if (message._tag === "Chunk") {
            chunks.push(...message.values);
            socket.send(JSON.stringify({ _tag: "Ack", requestId }));
          }
          if (message._tag === "Exit") {
            socket.removeEventListener("message", hear);
            resolve({ chunks, exit: message.exit });
          }
        }
      };
      socket.addEventListener("message", hear);
      socket.send(JSON.stringify({ _tag: "Request", id: requestId, tag, payload, headers: [] }));
    });
  // The user's own choice of a model is used whatever the probe of its program says.
  const chosen = await call("server.updateSettings", {
    patch: {
      textGenerationFallback: "any",
      textGenerationModelSelection: { instanceId: "codex", model: "gpt-5" },
      textGenerationModelSelectionExplicit: true,
    },
  });
  if (chosen.exit._tag !== "Success") throw new Error(JSON.stringify(chosen.exit));
  const cases = NodeFS.readFileSync(NodePath.join(here, "cases.json"), "utf8");
  const lines = [];
  const state = `${here.replaceAll("\\", "/")}/state.sh`;
  for (const { name, method, payload } of JSON.parse(cases.replaceAll("<root>", root))) {
    const answer = await call(method, payload);
    const left = NodeFS.existsSync(state)
      ? { left: run("sh", [state, payload.cwd], { env: environment }) }
      : {};
    lines.push(JSON.stringify({ name, ...answer, ...left }));
  }
  if (NodeFS.existsSync(state))
    NodeFS.copyFileSync(`${root}/prompts.ndjson`, NodePath.join(here, "prompts.ndjson"));
  socket.close();
  NodeFS.writeFileSync(
    NodePath.join(here, "node.ndjson"),
    lines.map((line) => `${line.replaceAll(root, "<root>")}\n`).join(""),
  );
} finally {
  started.kill();
}
