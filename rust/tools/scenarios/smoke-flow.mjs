/**
 * What a new user does first, on an empty home, and the same on the home of an older version. They
 * run before all others against `ortresd --without-node`, and sign in by the printed link alone,
 * so that no `t3` command has to work.
 */
import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import { authClient } from "./auth-requests.mjs";
import { isolate as isolateClaude, MODEL as CLAUDE } from "./claude-flow.mjs";
import { dispatch, INSTANCE as CODEX_INSTANCE, isolate, MODEL as CODEX } from "./codex-flow.mjs";
import {
  createProject,
  getProjection,
  launchThread,
  summarizeProjection,
  waitForPendingRequest,
  waitForRun,
} from "./flows.mjs";
import { makeGitRepository, sleep, unwrapExit } from "./harness.mjs";
import { headOf, makeOldDatabase } from "./old-database.mjs";
import { expect, expectEqual } from "./thread-flows.mjs";

const PAGE = "<!doctype html><title>Scenario page</title>";
const SETTLED_MS = 10_000;
const IDLE_MS = 60_000;
const LONG_IDLE_MS = 5 * 60_000;
const MANY_THREADS = 50;
/** From before the counts, the search texts and the task tables that later migrations add. */
const OLD_HEAD = 80;

async function until(what, find) {
  const deadline = Date.now() + 60_000;
  for (;;) {
    const found = await find();
    if (found) return found;
    if (Date.now() > deadline) throw new Error(`Timed out waiting for ${what}`);
    await sleep(50);
  }
}

/** Both agents in one folder, and the settings that name them. */
function agentsIn(folder, repoRoot) {
  const codex = isolate(folder, repoRoot);
  const claude = isolateClaude(folder, repoRoot);
  NodeFS.writeFileSync(NodePath.join(claude.root, "fixed-ids"), "");
  const pathKey = Object.keys(process.env).find((key) => key.toUpperCase() === "PATH") ?? "PATH";
  const programs = [codex, claude].map(({ program }) => NodePath.dirname(program));
  return {
    env: {
      ...claude.env,
      ...codex.env,
      [pathKey]: [...programs, process.env[pathKey] ?? ""].join(NodePath.delimiter),
    },
    settings: {
      defaultModelSelection: CODEX,
      providerInstances: {
        [CODEX_INSTANCE]: {
          driver: "codex",
          displayName: "Scenario Codex",
          enabled: true,
          config: { binaryPath: codex.program, homePath: codex.codexHome },
        },
        ...claude.providerInstances,
      },
    },
  };
}

/** Node finds the web app beside its own code only, so another one serves for ortresd alone. */
function webApp(folder, repoRoot) {
  const built = NodePath.join(repoRoot, "apps/web/dist");
  if (NodeFS.existsSync(NodePath.join(built, "index.html"))) return built;
  const made = NodePath.join(folder, "web");
  NodeFS.mkdirSync(made, { recursive: true });
  NodeFS.writeFileSync(NodePath.join(made, "index.html"), PAGE);
  return made;
}

/** Commits a file through the server and returns what Git has of it. */
async function commitFile(client, workspace) {
  const git = (...args) =>
    NodeChildProcess.execFileSync("git", args, { cwd: workspace, encoding: "utf8" }).trim();
  git("config", "user.name", "Scenario");
  git("config", "user.email", "scenario@example.invalid");
  const written = unwrapExit(
    await client.request("projects.writeFile", {
      cwd: workspace,
      relativePath: "docs/notes.md",
      contents: "A note.\n",
    }),
    "projects.writeFile",
  );
  const events = [];
  const exit = await new Promise((resolve) => {
    client.stream(
      "git.runStackedAction",
      {
        actionId: "smoke-commit",
        cwd: workspace,
        action: "commit",
        commitMessage: "Add a note",
      },
      (event) => events.push(event),
      resolve,
    );
  });
  unwrapExit(exit, "git.runStackedAction");
  expectEqual(events.at(-1)?.kind, "action_finished", "The end of the commit");
  const commit = {
    subject: git("log", "-1", "--format=%s"),
    files: git("show", "--name-only", "--format=", "HEAD").split(/\r?\n/),
    left: git("status", "--porcelain"),
  };
  expectEqual(
    commit,
    { subject: "Add a note", files: ["docs/notes.md"], left: "" },
    "What was committed",
  );
  return { written, commit };
}

function smokeFlow(name, { old = false } = {}) {
  return {
    name,
    smoke: true,
    async run({ startPeer, repoRoot, noteMemory, memoryLong }, record) {
      let step = 0;
      const nextId = () =>
        `50c1a100-${(++step).toString(16).padStart(4, "0")}-4000-8000-000000000000`;
      let agents;
      const start = (options, settings = null) =>
        startPeer({
          ...options,
          prepare(folder) {
            agents ??= agentsIn(folder, repoRoot);
            return {
              env: agents.env,
              settings: settings && { ...agents.settings, ...settings },
              staticDir: webApp(folder, repoRoot),
            };
          },
        });
      const project = async (client, folder, title) => {
        const workspace = makeGitRepository(folder);
        const ids = { projectId: nextId(), projectCommandId: nextId() };
        await createProject(client, ids, workspace, title);
        return { workspace, projectId: ids.projectId };
      };
      const launch = async (client, input, text) => {
        const threadId = nextId();
        const initialMessage = { messageId: nextId(), text, attachments: [] };
        await launchThread(client, { commandId: nextId(), threadId, ...input, initialMessage });
        return threadId;
      };
      const send = (client, threadId, modelSelection, text) =>
        dispatch(client, {
          type: "message.dispatch",
          createdBy: "user",
          creationSource: "web",
          commandId: nextId(),
          threadId,
          messageId: nextId(),
          text,
          attachments: [],
          modelSelection,
          dispatchMode: { type: "start_immediately" },
        });
      const over = async (client, threadId, ordinal) => {
        const { status } = await waitForRun(client, threadId, ordinal);
        expectEqual(status, "completed", `Run ${ordinal}`);
      };
      const seen = async (client, threadId) =>
        summarizeProjection(await getProjection(client, threadId));

      let server;
      let socket;
      try {
        let tmp;
        let older;
        if (old) {
          server = await start({ backend: "node" }, { projectSettingsFolded: true });
          ({ tmp } = server);
          const { client } = server;
          const { projectId } = await project(client, NodePath.join(tmp, "older"), "Older");
          const input = { projectId, title: "Older thread", modelSelection: CODEX };
          const threadId = await launch(client, input, "Say hello");
          await over(client, threadId, 1);
          older = { threadId, seen: await seen(client, threadId) };
          await server.stop({ keep: true });
          server = undefined;

          older.database = NodePath.join(tmp, "home", "userdata", "statev2.sqlite");
          older.head = headOf(older.database);
          const file = NodePath.join(tmp, "older.sqlite");
          await makeOldDatabase({ repoRoot, source: older.database, file, head: OLD_HEAD });
          for (const suffix of ["-wal", "-shm"]) {
            NodeFS.rmSync(`${older.database}${suffix}`, { force: true });
          }
          NodeFS.copyFileSync(file, older.database);
          expectEqual(headOf(older.database), OLD_HEAD, "The version of the older database");
        }

        server = await start({ tmp, signIn: false });
        ({ tmp } = server);
        if (older !== undefined) {
          expectEqual(headOf(older.database), older.head, "The version after the start");
        }
        if (noteMemory !== undefined) {
          await sleep(SETTLED_MS);
          noteMemory(`${SETTLED_MS / 1000} s after the start`, server);
        }
        const page = await fetch(`${server.origin}/`, { headers: { accept: "text/html" } });
        const html = await page.text();
        const isHere = server.backend === "without-node" || html.includes("<title>");
        if (isHere) expect(page.ok && html.includes("<title>"), "The web page", html);
        else console.log(`[${name}] Node has no web app here, so its page is not opened`);

        const link = await until("the pairing link", () => server.startupLink());
        const credential = new URLSearchParams(new URL(link).hash.slice(1)).get("token");
        const pair = authClient(server, repoRoot, record);
        const paired = await pair.call("pair", 200, "POST", "/api/auth/browser-session", {
          json: { credential },
        });
        const cookie = { cookie: paired.headers.getSetCookie()[0].split(";")[0] };
        const connect = async () => {
          const auth = authClient(server, repoRoot, () => {});
          socket = await auth.connect({
            wsTicket: await auth.ticketFor({ ...cookie, origin: server.origin }),
          });
        };
        const ask = async (method, payload) =>
          unwrapExit(await socket.request(method, payload), method);
        await connect();

        await ask("server.updateSettings", { patch: agents.settings });
        const wanted = Object.keys(agents.settings.providerInstances);
        await until("both agents in the config", async () => {
          const { providers } = await ask("server.getConfig", {});
          return wanted.every((id) => providers.some(({ instanceId }) => instanceId === id));
        });

        const { workspace, projectId } = await project(
          socket,
          NodePath.join(tmp, "workspace"),
          "Smoke",
        );
        const threads = [];
        for (const modelSelection of [CODEX, CLAUDE]) {
          const agent = modelSelection.instanceId;
          const title = `Thread of ${agent}`;
          const input = { projectId, title, modelSelection, runtimeMode: "approval-required" };
          const threadId = await launch(socket, input, "Please run the command");
          const pending = await waitForPendingRequest(socket, threadId);
          record(`${agent}: asks`, pending.kind);
          await dispatch(socket, {
            type: "runtime-request.respond",
            commandId: nextId(),
            threadId,
            requestId: pending.id,
            decision: "accept",
          });
          await over(socket, threadId, 1);
          threads.push({ agent, threadId, modelSelection });
        }
        record("a commit", await commitFile(socket, workspace));

        if (older !== undefined) {
          expectEqual(await seen(socket, older.threadId), older.seen, "The older thread");
          await send(socket, older.threadId, CODEX, "Say hello again");
          await over(socket, older.threadId, 2);
          const thread = await seen(socket, older.threadId);
          record("the older thread goes on", thread);
          threads.push({ agent: "older", threadId: older.threadId });
        }
        const before = [];
        for (const { threadId } of threads) before.push(await seen(socket, threadId));
        socket.close();
        const { port } = server;
        await server.stop({ keep: true });
        server = undefined;
        server = await start({ tmp, port, signIn: false });
        await connect();
        for (const [index, { agent, threadId }] of threads.entries()) {
          const now = await seen(socket, threadId);
          expectEqual(now, before[index], `The thread of ${agent} after the restart`);
          record(`${agent}: after the restart`, now);
        }
        for (const { agent, threadId, modelSelection } of threads.slice(0, 2)) {
          await send(socket, threadId, modelSelection, "Say hello");
          await over(socket, threadId, 2);
          record(`${agent}: goes on`, (await seen(socket, threadId)).messages);
        }
        if (noteMemory !== undefined) {
          noteMemory("after the smoke flow", server);
          await sleep(IDLE_MS);
          noteMemory(`after ${IDLE_MS / 1000} s idle`, server);
        }
        if (memoryLong && !old) {
          await sleep(LONG_IDLE_MS - IDLE_MS);
          noteMemory(`after ${LONG_IDLE_MS / 1000} s idle`, server);
          for (let made = 1; made <= MANY_THREADS; made += 1) {
            const input = { projectId, title: `Thread ${made}`, modelSelection: CODEX };
            await over(socket, await launch(socket, input, "Say hello"), 1);
          }
          noteMemory(`after ${MANY_THREADS} threads more`, server);
          socket.close();
          const { port: samePort } = server;
          await server.stop({ keep: true });
          server = undefined;
          server = await start({ tmp, port: samePort, signIn: false });
          await connect();
          // As a client that shows the list of threads.
          socket.stream("orchestration.subscribeShell", {}, () => {});
          await sleep(IDLE_MS);
          noteMemory(`${IDLE_MS / 1000} s after a start with those threads`, server);
        }
      } finally {
        socket?.close();
        await server?.stop();
      }
    },
  };
}

export const smokeFlows = [smokeFlow("smoke"), smokeFlow("smoke-old-database", { old: true })];
