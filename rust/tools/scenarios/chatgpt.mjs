#!/usr/bin/env node
// The ChatGPT sign-in of managed Codex, with a real Node and a real ortresd on one home. ortresd
// starts as the desktop starts it (`--attach`) and must be a debug build with `fake-openai`.
// OpenAI and Codex are fakes: no request leaves this machine.
import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import * as NodeReadline from "node:readline";
import * as NodeURL from "node:url";

import { startFakeOpenai } from "./fake-openai.mjs";
import { createProject, getProjection, launchThread, makeIds, waitForThread } from "./flows.mjs";
import { keepClosed } from "./closed-world.mjs";
import {
  createRpcClient,
  issueToken,
  killTree,
  makeGitRepository,
  offlineEnv,
  reservePort,
  sanitizedEnv,
  sleep,
  TERMINAL_RUN_STATUSES,
  unwrapExit,
  waitForRuntime,
} from "./harness.mjs";
import { nodeBin } from "./node-reference.mjs";

const repoRoot = NodePath.resolve(
  NodePath.dirname(NodeURL.fileURLToPath(import.meta.url)),
  "../../..",
);
const INSTANCE = "codex";
const MODEL = { instanceId: INSTANCE, model: "scenario-codex" };
const START_TIMEOUT_MS = 90_000;
/** Node waits 40 seconds for a lock and 20 for OpenAI. */
const TOKEN_TIMEOUT_MS = 90_000;

function parseArgs(argv) {
  const options = { ortresd: undefined, nodeOnly: false, keep: false, verbose: false };
  for (let index = 0; index < argv.length; index += 1) {
    const arg = argv[index];
    if (arg === "--ortresd") options.ortresd = NodePath.resolve(argv[++index]);
    else if (arg === "--node-only") options.nodeOnly = true;
    else if (arg === "--keep") options.keep = true;
    else if (arg === "--verbose") options.verbose = true;
    else throw new Error(`Unknown argument: ${arg}`);
  }
  if (options.nodeOnly === (options.ortresd !== undefined)) {
    throw new Error("Pass either --ortresd <debug build with fake-openai> or --node-only");
  }
  return options;
}

const options = parseArgs(process.argv.slice(2));
const tmp = NodeFS.mkdtempSync(NodePath.join(NodeOS.tmpdir(), "ortres-chatgpt-"));
const home = NodePath.join(tmp, "home");
const userdata = NodePath.join(home, "userdata");
const secretsDirectory = NodePath.join(userdata, "secrets");
const codexRoot = NodePath.join(tmp, "codex");
const openai = await startFakeOpenai();
/** All that each process printed and the servers told a client, by where it came from. */
const printed = new Map();
const note = (source, text) => {
  printed.set(source, (printed.get(source) ?? "") + text);
  if (options.verbose) process.stderr.write(`[${source}] ${text}\n`);
};

async function until(what, holds, timeoutMs = 60_000) {
  const deadline = Date.now() + timeoutMs;
  for (;;) {
    const held = await holds();
    if (held) return held;
    if (Date.now() > deadline) throw new Error(`Waited too long for ${what}`);
    await sleep(50);
  }
}

function within(what, promise, timeoutMs = TOKEN_TIMEOUT_MS) {
  let timer;
  const late = new Promise((_, reject) => {
    timer = setTimeout(() => reject(new Error(`Waited too long for ${what}`)), timeoutMs);
  });
  return Promise.race([promise, late]).finally(() => clearTimeout(timer));
}

function expect(what, actual, expected) {
  if (actual !== expected) throw new Error(`${what}: ${actual}, not ${expected}`);
}

/** The scenario Codex is the only `codex` on PATH, which a managed instance also looks at. */
function prepare() {
  const script = NodePath.join(repoRoot, "rust/tools/scenarios/fake-codex.mjs");
  const bin = NodePath.join(codexRoot, "bin");
  const codexHome = NodePath.join(codexRoot, "home");
  const userHome = NodePath.join(tmp, "user");
  for (const folder of [bin, codexHome, NodePath.join(userHome, "AppData", "Local"), userdata]) {
    NodeFS.mkdirSync(folder, { recursive: true });
  }
  if (NodePath.sep === "\\") {
    NodeFS.writeFileSync(
      NodePath.join(bin, "codex.cmd"),
      `@"${process.execPath}" "${script}" "${codexRoot}" %*\r\n`,
    );
  } else {
    const program = NodePath.join(bin, "codex");
    NodeFS.writeFileSync(
      program,
      `#!/bin/sh\nexec "${process.execPath}" "${script}" "${codexRoot}" "$@"\n`,
    );
    NodeFS.chmodSync(program, 0o755);
  }
  const settings = {
    projectSettingsFolded: true,
    defaultModelSelection: MODEL,
    providerInstances: {
      [INSTANCE]: {
        driver: "codex",
        displayName: "Scenario Codex",
        enabled: true,
        config: { setupMode: "managed", homePath: codexHome },
      },
    },
  };
  NodeFS.writeFileSync(NodePath.join(userdata, "settings.json"), JSON.stringify(settings));
  const pathKey = Object.keys(process.env).find((key) => key.toUpperCase() === "PATH") ?? "PATH";
  return keepClosed(
    sanitizedEnv({
      ...offlineEnv(tmp),
      HOME: userHome,
      USERPROFILE: userHome,
      CODEX_HOME: NodePath.join(userHome, ".codex"),
      OPENAI_API_KEY: "",
      ORTRESD_FAKE_OPENAI: openai.origin,
      [pathKey]: `${bin}${NodePath.delimiter}${process.env[pathKey] ?? ""}`,
    }),
    { throughProxy: true },
  );
}
const env = prepare();

const exitOf = (child) =>
  new Promise((resolve) => child.once("exit", (code, signal) => resolve(signal ?? code)));

async function startOrtresd() {
  const child = NodeChildProcess.spawn(options.ortresd, ["--attach"], {
    cwd: repoRoot,
    env,
    stdio: ["pipe", "pipe", "pipe"],
    windowsHide: true,
  });
  const exited = exitOf(child);
  // It may be killed while Node still prints.
  child.stdin.on("error", () => {});
  child.stderr.on("data", (data) => note("ortresd stderr", String(data)));
  let attach;
  let isReady = false;
  NodeReadline.createInterface({ input: child.stdout }).on("line", (line) => {
    if (line.startsWith("ORTRESD_ATTACH ")) attach = JSON.parse(line.slice(15));
    else if (line.startsWith("ORTRESD_READY ")) isReady = true;
    else note("ortresd", `${line}\n`);
  });
  await until("ortresd to attach", () => attach, START_TIMEOUT_MS);
  return { child, exited, attach, isReady: () => isReady };
}

let sessionToken;
async function connect(origin) {
  sessionToken ??= await issueToken(repoRoot, home, env, START_TIMEOUT_MS);
  const ticket = await until("a WebSocket ticket", async () => {
    try {
      const response = await fetch(`${origin}/api/auth/websocket-ticket/rpc`, {
        method: "POST",
        headers: { authorization: `Bearer ${sessionToken}` },
      });
      return response.ok ? (await response.json()).ticket : undefined;
    } catch {
      return undefined;
    }
  });
  const url = new URL("/ws", origin.replace("http", "ws"));
  url.search = `?orchestrationProtocol=2&wsTicket=${encodeURIComponent(ticket)}`;
  const client = createRpcClient(url.toString());
  await client.ready;
  return client;
}

/** A server on the one home of this run: ortresd in front of Node, or Node alone. */
async function startServer({ withOrtresd }) {
  const ortresd = withOrtresd ? await startOrtresd() : undefined;
  const port = await reservePort();
  NodeFS.rmSync(NodePath.join(userdata, "server-runtime.json"), { force: true });
  const reroute = NodePath.join(repoRoot, "rust/tools/scenarios/fake-openai-reroute.mjs");
  const node = NodeChildProcess.spawn(
    process.execPath,
    [
      "--import",
      NodeURL.pathToFileURL(reroute).href,
      nodeBin,
      "--base-dir",
      home,
      "--port",
      String(port),
      "--host",
      "127.0.0.1",
      "--no-browser",
    ],
    {
      cwd: repoRoot,
      env: {
        ...env,
        ...(ortresd === undefined
          ? {}
          : {
              ORTRES_SIDECAR_PORT: String(ortresd.attach.internalPort),
              ORTRES_SIDECAR_SECRET: ortresd.attach.secret,
              ORTRES_ORTRESD_URL: ortresd.attach.ortresdUrl,
            }),
      },
      stdio: ["ignore", "pipe", "pipe"],
      windowsHide: true,
      detached: NodePath.sep !== "\\",
    },
  );
  const nodeExited = exitOf(node);
  node.stdout.on("data", (data) => {
    note("node", String(data));
    if (ortresd?.child.stdin.writable) ortresd.child.stdin.write(data);
  });
  node.stderr.on("data", (data) => note("node stderr", String(data)));
  const server = {
    client: undefined,
    async killOrtresd() {
      ortresd.child.kill("SIGKILL");
      await within("ortresd to die", ortresd.exited);
    },
    async stop() {
      server.client?.close();
      killTree(node);
      await Promise.race([nodeExited, sleep(10_000)]);
      if (ortresd !== undefined && ortresd.child.exitCode === null) {
        ortresd.child.stdin.end();
        await Promise.race([ortresd.exited, sleep(10_000)]);
        if (ortresd.child.exitCode === null) ortresd.child.kill("SIGKILL");
      }
    },
  };
  running = server;
  const died = nodeExited.then((code) => {
    throw new Error(`Node ended before it was ready (${code})`);
  });
  died.catch(() => {});
  await Promise.race([waitForRuntime(home, START_TIMEOUT_MS), died]);
  if (ortresd !== undefined) {
    await Promise.race([until("ortresd to listen", ortresd.isReady, START_TIMEOUT_MS), died]);
  }
  server.client = await connect(`http://127.0.0.1:${port}`);
  return server;
}
let running;

const ok = async (client, tag, payload) => {
  const value = unwrapExit(await client.request(tag, payload), tag);
  note("client", JSON.stringify(value) ?? "");
  return value;
};

const isSignedIn = (client, status = "authenticated") =>
  until(`the provider to be ${status}`, async () => {
    const { providers } = await ok(client, "server.getConfig", {});
    return providers.find((one) => one.instanceId === INSTANCE)?.auth.status === status;
  });

function watchSignIn(client) {
  const watched = { state: undefined };
  const { interrupt } = client.stream(
    "provider.auth.subscribe",
    { instanceId: INSTANCE },
    (state) => {
      watched.state = state;
      note("client", JSON.stringify(state));
    },
  );
  return Object.assign(watched, { interrupt });
}

async function signIn(client) {
  const watched = watchSignIn(client);
  const { flowId } = await ok(client, "provider.auth.start", {
    instanceId: INSTANCE,
    methodId: "chatgpt",
  });
  const state = await until("the address of the sign-in", () =>
    watched.state?.flowId === flowId && watched.state.interaction ? watched.state : undefined,
  );
  await openai.browse(state.interaction.url);
  await until("the sign-in", () => {
    if (watched.state.phase === "failed") {
      throw new Error(`The sign-in failed: ${JSON.stringify(watched.state)}`);
    }
    return watched.state.phase === "succeeded";
  });
  watched.interrupt();
  await isSignedIn(client);
}

const codexLog = () => {
  const file = NodePath.join(codexRoot, "codex.ndjson");
  if (!NodeFS.existsSync(file)) return [];
  // What follows the last line break is still being written.
  return NodeFS.readFileSync(file, "utf8").split("\n").slice(0, -1).map(JSON.parse);
};
const turns = () => codexLog().filter((entry) => entry.method === "turn/start");

/** Asks for a token as the Codex process with `pid` does: with the command in its arguments. */
function askForToken(pid) {
  const { args } = codexLog().find((entry) => entry.pid === pid && entry.args !== undefined);
  const provider = args.find((arg) => arg.startsWith("model_providers.openai_token_sharing="));
  const [, command, list] = /auth=\{command=(.*),args=(\[.*\]),timeout_ms=/u.exec(provider);
  const child = NodeChildProcess.spawn(JSON.parse(command), JSON.parse(list), {
    cwd: repoRoot,
    env,
    stdio: ["ignore", "pipe", "pipe"],
    windowsHide: true,
  });
  let token = "";
  child.stdout.on("data", (data) => (token += data));
  child.stderr.on("data", (data) => note("helper stderr", String(data)));
  return within(
    "a token",
    new Promise((resolve) => {
      child.once("close", (code) => resolve(code === 0 ? token.trim() : undefined));
    }),
  );
}

async function expectRenewedToken(pid, renewedBy) {
  const token = await askForToken(pid);
  if (token === undefined || !openai.accessTokens.has(token)) {
    throw new Error("The session got no token");
  }
  if (renewedBy !== undefined) expect("The last renewal is by", openai.renewals.at(-1), renewedBy);
}

const isRunning = (pid) => {
  try {
    process.kill(pid, 0);
    return true;
  } catch {
    return false;
  }
};

const ids = makeIds();
const { threadId } = ids;
let nextId = 100;
const makeId = () =>
  ids.projectId.replace(/[0-9a-f]{12}$/u, (nextId++).toString(16).padStart(12, "0"));

/** Sends a message, and gives the Codex process that took it once its turn has begun. */
async function send(client, text) {
  const before = turns().length;
  await ok(client, "orchestration.dispatchCommand", {
    type: "message.dispatch",
    createdBy: "user",
    creationSource: "web",
    commandId: makeId(),
    threadId,
    messageId: makeId(),
    text,
    attachments: [],
    modelSelection: MODEL,
    dispatchMode: { type: "start_immediately" },
  });
  return await until("Codex to take the message", () => turns()[before]?.pid);
}

const ended = async (client, ordinal, status) => {
  const run = await waitForThread(client, threadId, ({ runs }) =>
    runs.find(
      (one) =>
        one.ordinal === ordinal &&
        TERMINAL_RUN_STATUSES.has(one.status) &&
        (one.status !== "completed" || one.checkpointId !== null),
    ),
  );
  expect(`Turn ${ordinal} is`, run.status, status);
};

/** The records of the connection, which hold the one refresh token that still works. */
const records = () =>
  NodeFS.readdirSync(secretsDirectory)
    .filter((name) => name.endsWith(".bin"))
    .map((name) => NodeFS.readFileSync(NodePath.join(secretsDirectory, name), "utf8"));
const savedRefreshToken = () =>
  records()
    .map((record) => /"refreshToken":"([^"]+)"/u.exec(record)?.[1])
    .find((token) => token !== undefined);

/**
 * A server that is killed leaves its lock, which the next one takes over once it is two minutes
 * old. Makes it that old.
 */
function ageLock() {
  const locks = NodeFS.readdirSync(secretsDirectory).filter((name) => name.endsWith(".bin.lock"));
  expect("The locks of a killed server", locks.length, 1);
  const longAgo = new Date(Date.now() - 180_000);
  NodeFS.utimesSync(NodePath.join(secretsDirectory, locks[0]), longAgo, longAgo);
}

const front = options.nodeOnly ? "node" : "ortresd";
const startBoth = () => startServer({ withOrtresd: !options.nodeOnly });
let server;
let codex;
let ordinal = 0;

const flows = [
  [
    "sign in",
    async () => {
      server = await startBoth();
      await signIn(server.client);
      expect("The sign-in is by", openai.signIns.join(), front);
    },
  ],
  [
    "start a session with the token",
    async () => {
      const workspace = makeGitRepository(NodePath.join(tmp, "workspace"));
      await createProject(server.client, ids, workspace, "ChatGPT Project");
      await launchThread(server.client, {
        commandId: ids.launchCommandId,
        threadId,
        projectId: ids.projectId,
        title: "ChatGPT thread",
        modelSelection: MODEL,
        initialMessage: { messageId: ids.firstMessageId, text: "Say hello", attachments: [] },
      });
      await ended(server.client, ++ordinal, "completed");
      codex = turns()[0].pid;
      await expectRenewedToken(codex, front);
    },
  ],
  [
    "renew while a session runs",
    async () => {
      expect("The turn is taken by", await send(server.client, "Please wait"), codex);
      ordinal += 1;
      const renewals = openai.renewals.length;
      await Promise.all([expectRenewedToken(codex), expectRenewedToken(codex)]);
      if (openai.renewals.length < renewals + 1) throw new Error("Nothing was renewed");
      const waiting = (await getProjection(server.client, threadId)).runs.at(-1);
      expect("After the renewal the turn is", waiting.status, "running");
      await ok(server.client, "orchestration.dispatchCommand", {
        type: "run.interrupt",
        commandId: makeId(),
        threadId,
        runId: waiting.id,
      });
      await ended(server.client, ordinal, "interrupted");
    },
  ],
  ...(options.nodeOnly
    ? []
    : [
        [
          "kill ortresd while it renews, and go on with Node",
          async () => {
            const renewal = openai.loseNextRenewal("before");
            const asked = askForToken(codex);
            expect("The renewal is by", await within("a renewal", renewal.entered), "ortresd");
            await server.killOrtresd();
            renewal.lose();
            ageLock();
            const token = await asked;
            if (!openai.accessTokens.has(token)) throw new Error("The session got no token");
            expect("The last renewal is by", openai.renewals.at(-1), "node");
            await server.stop();

            server = await startServer({ withOrtresd: false });
            await isSignedIn(server.client);
            codex = await send(server.client, "Say hello to Node alone");
            await ended(server.client, ++ordinal, "completed");
            await expectRenewedToken(codex, "node");
          },
        ],
      ]),
  [
    "restart",
    async () => {
      await server.stop();
      server = await startBoth();
      await isSignedIn(server.client);
      codex = await send(server.client, "Say hello after the restart");
      await ended(server.client, ++ordinal, "completed");
      await expectRenewedToken(codex, front);
      expect("The sign-ins until here", openai.signIns.length, 1);
      // A check of the provider may be renewing it.
      await until("a saved token that works", () => openai.isLive(savedRefreshToken()));
    },
  ],
  [
    "sign out while a session runs",
    async () => {
      expect("The turn is taken by", await send(server.client, "Please wait"), codex);
      ordinal += 1;
      await ok(server.client, "provider.auth.logout", { instanceId: INSTANCE });
      await isSignedIn(server.client, "unauthenticated");
      await until("Codex to end", () => !isRunning(codex));
      const run = await waitForThread(server.client, threadId, ({ runs }) =>
        runs.find((one) => one.ordinal === ordinal && TERMINAL_RUN_STATUSES.has(one.status)),
      );
      if (run.status === "completed") throw new Error("The turn completed without a sign-in");
      expect("The sign-out is by", openai.signOuts.join(), front);
      expect("The saved token", savedRefreshToken(), undefined);
      expect("A token after the sign-out", await askForToken(codex), undefined);
    },
  ],
  [
    "sign in again",
    async () => {
      await signIn(server.client);
      codex = await send(server.client, "Say hello after the sign-in");
      await ended(server.client, ++ordinal, "completed");
      await expectRenewedToken(codex, front);
    },
  ],
  ...(options.nodeOnly
    ? []
    : [
        [
          "kill ortresd after OpenAI's answer, which ends the sign-in",
          async () => {
            const renewal = openai.loseNextRenewal("after");
            const asked = askForToken(codex);
            await within("a renewal", renewal.entered);
            await server.killOrtresd();
            renewal.lose();
            ageLock();
            expect("A token of the lost renewal", await asked, undefined);
            await server.stop();
            const [reused, ...others] = openai.problems.splice(0);
            expect("OpenAI refused", reused, "a spent refresh token, from node");
            expect("Other refusals", others.join(), "");

            server = await startServer({ withOrtresd: false });
            await isSignedIn(server.client, "unauthenticated");
            await signIn(server.client);
            expect("The sign-in is by", openai.signIns.at(-1), "node");
            codex = await send(server.client, "Say hello after the lost renewal");
            await ended(server.client, ++ordinal, "completed");
            await expectRenewedToken(codex, "node");
          },
        ],
      ]),
  [
    "keep every token out of output, logs and files",
    async () => {
      await server.stop();
      const tokens = [...openai.secrets].map((token) => Buffer.from(token));
      const holds = (bytes) => tokens.some((token) => bytes.includes(token));
      // Without this a search that finds nothing would pass.
      expect("The saved record holds a token", holds(Buffer.from(records().join())), true);
      const sources = [...printed].filter(([, text]) => holds(Buffer.from(text)));
      expect("Outputs with a token", sources.map(([source]) => source).join(", "), "");
      const files = NodeFS.readdirSync(tmp, { recursive: true, withFileTypes: true })
        .filter((entry) => entry.isFile())
        .map((entry) => NodePath.join(entry.parentPath, entry.name))
        .filter((file) => !file.startsWith(`${secretsDirectory}${NodePath.sep}`));
      const logs = files.filter((file) => file.startsWith(NodePath.join(userdata, "logs")));
      if (logs.length === 0) throw new Error("There are no log files to search");
      const leaks = files.filter((file) => holds(NodeFS.readFileSync(file)));
      const named = leaks.map((file) => NodePath.relative(tmp, file)).join(", ");
      expect("Files with a token", named, "");
      console.log(
        `  searched ${files.length} files (${logs.length} logs) for ${tokens.length} tokens`,
      );
    },
  ],
];

let failed = false;
try {
  for (const [name, run] of flows) {
    const started = Date.now();
    await run();
    if (openai.problems.length > 0) throw new Error(`OpenAI saw ${openai.problems.join(", ")}`);
    console.log(`PASS ${name} (${((Date.now() - started) / 1000).toFixed(1)} s)`);
  }
} catch (error) {
  failed = true;
  console.error(`FAIL ${error?.stack ?? error}`);
  for (const [source, text] of printed) {
    if (source === "client") continue;
    let tail = text.slice(-6_000);
    for (const token of openai.secrets) tail = tail.replaceAll(token, "<token>");
    console.error(`--- ${source}\n${tail}`);
  }
} finally {
  await running?.stop();
  openai.close();
  if (options.keep) console.log(`Kept ${tmp}`);
  else NodeFS.rmSync(tmp, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
}
process.exit(failed ? 1 : 0);
