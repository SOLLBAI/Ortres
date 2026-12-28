// Records what a throwaway Node server answers to `cases.json`, on an empty home and without network.
// Run from the repository root: node rust/fixtures/golden/projects.mutate/record.mjs
import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodeNet from "node:net";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";

import { createPathMask, sleep, startBackend } from "../../../tools/scenarios/harness.mjs";

const here = import.meta.dirname;
const repoRoot = NodePath.resolve(here, "../../../..");
const temp = NodeFS.realpathSync.native(
  NodeFS.mkdtempSync(NodePath.join(NodeOS.tmpdir(), "projects-mutate-")),
);
const root = temp.replaceAll("\\", "/");
const git = (...args) =>
  NodeChildProcess.execFileSync("git", ["-c", "user.name=t", "-c", "user.email=t@t", ...args], {
    stdio: "ignore",
    env: { ...process.env, GIT_CONFIG_GLOBAL: "/dev/null", GIT_CONFIG_NOSYSTEM: "1" },
  });

for (const folder of ["plain", "extra", "other", "work", "files/owner"]) {
  NodeFS.mkdirSync(NodePath.join(temp, folder), { recursive: true });
}
NodeFS.writeFileSync(NodePath.join(temp, "work/a.txt"), "one\n");
git("init", "-q", "-b", "main", NodePath.join(temp, "work"));
git("-C", NodePath.join(temp, "work"), "add", ".");
git("-C", NodePath.join(temp, "work"), "commit", "-q", "-m", "x");
git(
  "clone",
  "-q",
  "--bare",
  NodePath.join(temp, "work"),
  NodePath.join(temp, "files/owner/ok.git"),
);

// Takes every connection and never answers.
const sockets = [];
const silent = NodeNet.createServer((socket) => {
  socket.on("error", () => {});
  sockets.push(socket);
});
await new Promise((resolve) => silent.listen(0, "127.0.0.1", resolve));
const port = String(silent.address().port);

const place = (value) =>
  JSON.parse(JSON.stringify(value).replaceAll("<ROOT>", root).replaceAll("<PORT>", port));
const mask = createPathMask([["ROOT", temp]]);
const redact = (value) =>
  JSON.parse(
    mask(JSON.stringify(value))
      .replaceAll(`:${port}`, ":<PORT>")
      .replace(/\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d+Z/g, "<TIME>"),
  );

const cases = JSON.parse(NodeFS.readFileSync(NodePath.join(here, "cases.json"), "utf8"));
const server = await startBackend({ backend: "node", repoRoot });
const clones = new Map();
try {
  server.client.stream("subscribeProjectClones", {}, (list) => {
    clones.clear();
    for (const clone of list) clones.set(clone.projectId, clone.phase);
  });
  const lines = [];
  let running = 0;
  for (const entry of cases) {
    const exit = await server.client.request(entry.method, place(entry.payload));
    for (const [id, phase] of Object.entries(entry.then ?? {})) {
      const deadline = Date.now() + 60_000;
      if (phase === "running") running += 1;
      while ((clones.get(id) ?? null) !== phase || sockets.length < running) {
        if (Date.now() > deadline) throw new Error(`${entry.name}: ${id} is ${clones.get(id)}`);
        await sleep(20);
      }
    }
    const folders = Object.fromEntries(
      (entry.look ?? []).map((path) => [path, NodeFS.existsSync(place(path))]),
    );
    lines.push(
      JSON.stringify({
        name: entry.name,
        exit: redact(exit._tag === "Success" ? { ok: exit.value } : { err: exit.cause }),
        ...(entry.look && { folders }),
      }),
    );
  }
  NodeFS.writeFileSync(NodePath.join(here, "node.ndjson"), `${lines.join("\n")}\n`);
} finally {
  await server.stop();
  for (const socket of sockets) socket.destroy();
  silent.close();
  NodeFS.rmSync(temp, { recursive: true, force: true });
}
