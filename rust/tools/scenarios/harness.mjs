import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodeNet from "node:net";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import * as NodeSqlite from "node:sqlite";

import { closeWorld, keepClosed } from "./closed-world.mjs";
import { nodeServers, witnessNode } from "./node-witness.mjs";
import { threadRefusals } from "./thread-tables.mjs";
import { nodeBin } from "./node-reference.mjs";

// Before any flow or recorder reads the environment.
closeWorld({ identity: true });

export const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

export const TERMINAL_RUN_STATUSES = new Set([
  "completed",
  "failed",
  "cancelled",
  "interrupted",
  "rolled_back",
]);

export function sanitizedEnv(extra = {}) {
  const env = {};
  for (const [key, value] of Object.entries(process.env)) {
    if (/^(ORTRES|T3CODE|T3)_/i.test(key)) continue;
    env[key] = value;
  }
  env.ORTRES_AUTO_BOOTSTRAP_PROJECT_FROM_CWD = "0";
  return { ...env, ...extra };
}

/** Configurations of its own for a server. What keeps it from the network is closed-world.mjs. */
export function offlineEnv(tmp) {
  const closed = "http://127.0.0.1:9";
  return {
    HTTP_PROXY: closed,
    HTTPS_PROXY: closed,
    http_proxy: closed,
    https_proxy: closed,
    NO_PROXY: "127.0.0.1,localhost",
    no_proxy: "127.0.0.1,localhost",
    GH_CONFIG_DIR: NodePath.join(tmp, "gh"),
    GH_TOKEN: "",
    GITHUB_TOKEN: "",
    GLAB_CONFIG_DIR: NodePath.join(tmp, "glab"),
    GITLAB_TOKEN: "",
    AZURE_CONFIG_DIR: NodePath.join(tmp, "azure"),
    AZURE_CORE_COLLECT_TELEMETRY: "0",
  };
}

const canListen = (port) =>
  new Promise((resolve) => {
    const server = NodeNet.createServer();
    server.once("error", () => resolve(false));
    server.listen(port, "127.0.0.1", () => server.close(() => resolve(true)));
  });

/**
 * A port no system hands out by itself: Linux starts at 32768, macOS and Windows at 49152. One of
 * those could go to a connection or to another server's port 0 before the server under test listens.
 */
export async function reservePort() {
  for (let attempt = 0; attempt < 100; attempt += 1) {
    const port = 20_000 + Math.floor(Math.random() * 12_000);
    if (await canListen(port)) return port;
  }
  throw new Error("No free port between 20000 and 32000");
}

export function makeGitRepository(root, files = {}) {
  const initial = {
    "README.md": "# Scenario workspace\n",
    "src/math.ts": "export const sum = (a: number, b: number) => a + b;\n",
    ...files,
  };
  for (const [relative, contents] of Object.entries(initial)) {
    const target = NodePath.join(root, relative);
    NodeFS.mkdirSync(NodePath.dirname(target), { recursive: true });
    NodeFS.writeFileSync(target, contents);
  }
  if (!NodeFS.existsSync(NodePath.join(root, ".git"))) {
    NodeFS.mkdirSync(root, { recursive: true });
    const git = (...args) =>
      NodeChildProcess.execFileSync("git", args, {
        cwd: root,
        encoding: "utf8",
        stdio: ["ignore", "pipe", "pipe"],
      });
    git("init", "--quiet", "--initial-branch=main");
    git("add", "--all");
    git(
      "-c",
      "user.name=Scenario",
      "-c",
      "user.email=scenario@example.invalid",
      "commit",
      "--quiet",
      "--message",
      "Initial commit",
    );
  }
  return root;
}

function replaySettings(repoRoot) {
  return {
    // As Node leaves the file at the first start with a project. Until then ortresd leaves the
    // settings to Node.
    projectSettingsFolded: true,
    // fx and Muse ask hosts of their own for their newest version, and a run has no network.
    enableProviderUpdateChecks: false,
    defaultModelSelection: { instanceId: "devReplay", model: "multi-turn" },
    providerInstances: {
      devReplay: {
        driver: "acpRegistry",
        displayName: "Replay (dev)",
        config: {
          source: "local",
          commandPath: process.execPath,
          commandArgs: [NodePath.join(repoRoot, "scripts/dev-replay-agent.ts")],
        },
      },
    },
  };
}

function writeSettings(home, settings) {
  const userdata = NodePath.join(home, "userdata");
  NodeFS.mkdirSync(userdata, { recursive: true });
  NodeFS.writeFileSync(
    NodePath.join(userdata, "settings.json"),
    `${JSON.stringify(settings, null, 2)}\n`,
  );
}

export function killTree(child) {
  if (child === undefined || child.exitCode !== null) return;
  if (NodePath.sep === "\\") {
    try {
      NodeChildProcess.execFileSync("taskkill", ["/pid", String(child.pid), "/T", "/F"], {
        stdio: "ignore",
      });
    } catch {
      try {
        child.kill();
      } catch {}
    }
    return;
  }
  try {
    process.kill(-child.pid, "SIGTERM");
  } catch {
    try {
      child.kill("SIGTERM");
    } catch {}
  }
}

export async function waitForRuntime(home, timeoutMs) {
  const file = NodePath.join(home, "userdata", "server-runtime.json");
  const started = Date.now();
  let lastError;
  while (Date.now() - started < timeoutMs) {
    try {
      if (NodeFS.existsSync(file)) {
        const parsed = JSON.parse(NodeFS.readFileSync(file, "utf8"));
        if (typeof parsed.origin === "string" && parsed.origin.length > 0) return parsed;
      }
    } catch (error) {
      lastError = error;
    }
    await sleep(25);
  }
  throw new Error(`Timed out waiting for ${file}${lastError ? `: ${lastError}` : ""}`);
}

/**
 * Whether a process signs clients in as ortresd does: it alone holds this lock for itself, from
 * before its first write to its end (auth/owner.rs). The `t3` commands decide by it too.
 */
export function isSignInTaken(home) {
  const file = NodePath.join(home, "userdata", "auth-owner.sqlite");
  if (!NodeFS.existsSync(file)) return false;
  const db = new NodeSqlite.DatabaseSync(file, { timeout: 0 });
  try {
    db.exec("BEGIN; SELECT * FROM sqlite_schema;");
    return false;
  } catch (error) {
    if (error.errcode === 5) return true;
    throw error;
  } finally {
    db.close();
  }
}

/** With `rustAuth` a server in which Node signs clients in would prove nothing. */
export function assertSignInTaken(home, logs) {
  if (isSignInTaken(home)) return;
  const reason = /ORTRES_RUST_AUTH has no effect[^\n"]*/.exec(logs)?.[0];
  throw new Error(
    `ortresd did not take over sign-in: ${reason ?? "it does not hold auth-owner.sqlite"}\n${logs}`,
  );
}

/** The next server on this home needs the lock an ortresd holds until its process is gone. */
async function waitForOrtresdExit(home) {
  const started = Date.now();
  for (;;) {
    const db = new NodeSqlite.DatabaseSync(NodePath.join(home, "userdata", "ortresd-owner.sqlite"));
    try {
      db.exec("BEGIN EXCLUSIVE");
      return;
    } catch (error) {
      if (Date.now() - started > 15_000) {
        throw new Error("The ortresd of a stopped t3 still runs", { cause: error });
      }
    } finally {
      db.close();
    }
    await sleep(100);
  }
}

/**
 * What DesktopBackendManager.ts does: `ortresd --attach` first, then the server with ortresd's
 * address in its environment and the desktop's bootstrap on fd 3, and the server's output goes to
 * ortresd. With `desktopHost` the server reads the desktop app's reports on fd 4 and writes its
 * requests to fd 5.
 */
async function spawnAsDesktop({ repoRoot, ortresdPath, env, home, port, desktopHost }) {
  const options = { cwd: repoRoot, windowsHide: true, detached: NodePath.sep !== "\\" };
  const spawnServer = (attached) => {
    const server = NodeChildProcess.spawn(process.execPath, [nodeBin, "--bootstrap-fd", "3"], {
      ...options,
      env: { ...env, ...attached },
      stdio: ["ignore", "pipe", "pipe", "pipe", ...(desktopHost ? ["pipe", "pipe"] : [])],
    });
    const bootstrap = {
      mode: "desktop",
      noBrowser: true,
      port,
      t3Home: home,
      host: "127.0.0.1",
      desktopBootstrapToken: "scenario-desktop",
      tailscaleServeEnabled: false,
      tailscaleServePort: 443,
      ...(desktopHost ? { desktopHostFd: 4, desktopHostControlFd: 5 } : {}),
    };
    server.stdio[3].end(`${JSON.stringify(bootstrap)}\n`);
    return server;
  };
  if (ortresdPath === undefined) return { server: spawnServer({}) };
  const ortresd = NodeChildProcess.spawn(ortresdPath, ["--attach"], {
    ...options,
    env,
    stdio: ["pipe", "pipe", "pipe"],
  });
  // It may end before the server's last output.
  ortresd.stdin.on("error", () => {});
  const attach = await new Promise((resolve, reject) => {
    let text = "";
    const onData = (data) => {
      text += data;
      const line = /^ORTRESD_ATTACH (.*)\n/m.exec(text);
      if (line === null) return;
      ortresd.stdout.off("data", onData);
      resolve(JSON.parse(line[1]));
    };
    ortresd.stdout.on("data", onData);
    ortresd.once("error", reject);
    ortresd.once("exit", (code) => reject(new Error(`ortresd exited before attaching (${code})`)));
  });
  const server = spawnServer({
    ORTRES_SIDECAR_PORT: String(attach.internalPort),
    ORTRES_SIDECAR_SECRET: attach.secret,
    ORTRES_ORTRESD_URL: attach.ortresdUrl,
  });
  server.stdout.pipe(ortresd.stdin);
  return { server, ortresd };
}

/** The address `t3 pair` puts in the link it prints for another device. */
function pairingOrigin(repoRoot, home, env) {
  const { stdout, stderr } = NodeChildProcess.spawnSync(
    process.execPath,
    [nodeBin, "pair", "--base-dir", home],
    { cwd: repoRoot, env, encoding: "utf8", timeout: 60_000 },
  );
  const link = /https?:\/\/\S+\/pair\b/.exec(stdout ?? "")?.[0];
  if (link === undefined) throw new Error(`t3 pair printed no link\n${stderr}`);
  return new URL(link).origin;
}

/** `t3` is the program and first arguments of the server's commands. */
export async function issueToken(repoRoot, home, env, timeoutMs, t3 = [process.execPath, nodeBin]) {
  const started = Date.now();
  let last = "";
  while (Date.now() - started < timeoutMs) {
    const result = NodeChildProcess.spawnSync(
      t3[0],
      [
        ...t3.slice(1),
        "auth",
        "session",
        "issue",
        "--base-dir",
        home,
        "--token-only",
        "--label",
        "scenario",
      ],
      { cwd: repoRoot, env, encoding: "utf8", timeout: 60_000 },
    );
    const token = String(result.stdout ?? "").trim();
    if (result.status === 0 && token.length > 0) return token;
    last = `${result.stderr ?? ""}`.trim();
    await sleep(200);
  }
  throw new Error(`Could not issue a session token: ${last}`);
}

/** The token for the code in the link that a server prints for its owner, which works once. */
async function exchangeLink(origin, readLink, timeoutMs) {
  const started = Date.now();
  while (readLink() === undefined) {
    if (Date.now() - started > timeoutMs) throw new Error("The server printed no pairing link");
    await sleep(25);
  }
  const response = await fetch(`${origin}/oauth/token`, {
    method: "POST",
    body: new URLSearchParams({
      grant_type: "urn:ietf:params:oauth:grant-type:token-exchange",
      subject_token: new URLSearchParams(new URL(readLink()).hash.slice(1)).get("token"),
      subject_token_type: "urn:t3:params:oauth:token-type:environment-bootstrap",
      requested_token_type: "urn:ietf:params:oauth:token-type:access_token",
    }),
  });
  const answer = await response.text();
  if (!response.ok) throw new Error(`The link signs nobody in: ${response.status} ${answer}`);
  return JSON.parse(answer).access_token;
}

function decodeWsMessage(data) {
  if (typeof data === "string") return JSON.parse(data);
  if (data instanceof ArrayBuffer) return JSON.parse(Buffer.from(data).toString("utf8"));
  if (ArrayBuffer.isView(data)) {
    return JSON.parse(Buffer.from(data.buffer, data.byteOffset, data.byteLength).toString("utf8"));
  }
  return JSON.parse(String(data));
}

export function createRpcClient(wsUrl) {
  const ws = new WebSocket(wsUrl);
  let nextId = 1;
  const pending = new Map();
  const streams = new Map();
  const open = new Promise((resolve, reject) => {
    ws.addEventListener("open", () => resolve());
    ws.addEventListener("error", () => reject(new Error("WebSocket failed to open")));
    ws.addEventListener("close", () => {
      for (const waiter of pending.values()) {
        waiter.reject(new Error("WebSocket closed before the request answered"));
      }
      pending.clear();
      for (const stream of streams.values()) stream.onExit?.({ _tag: "Failure", cause: [] });
      streams.clear();
    });
  });

  ws.addEventListener("message", (event) => {
    const message = decodeWsMessage(event.data);
    if (message._tag === "Chunk") {
      const stream = streams.get(message.requestId);
      if (stream !== undefined) {
        for (const value of message.values ?? []) stream.onValue(value);
        if (ws.readyState === WebSocket.OPEN) {
          ws.send(JSON.stringify({ _tag: "Ack", requestId: message.requestId }));
        }
      }
      return;
    }
    if (message._tag === "Exit") {
      const waiter = pending.get(message.requestId);
      if (waiter !== undefined) {
        pending.delete(message.requestId);
        waiter.resolve(message.exit);
      }
      const stream = streams.get(message.requestId);
      if (stream !== undefined) {
        streams.delete(message.requestId);
        stream.onExit?.(message.exit);
      }
      return;
    }
    if (message._tag === "Defect") {
      for (const waiter of pending.values())
        waiter.reject(new Error(`Defect: ${JSON.stringify(message.defect)}`));
      pending.clear();
    }
  });

  function send(message) {
    // A closed socket drops what is sent, and the answer would be awaited for ever.
    if (ws.readyState !== WebSocket.OPEN) throw new Error("The server is gone");
    ws.send(JSON.stringify(message));
  }

  function request(tag, payload = {}) {
    const id = nextId++;
    return new Promise((resolve, reject) => {
      pending.set(id, { resolve, reject });
      send({
        _tag: "Request",
        id,
        tag,
        payload,
        traceId: "0".repeat(32),
        spanId: "0".repeat(16),
        sampled: true,
        headers: [],
      });
    });
  }

  function stream(tag, payload, onValue, onExit) {
    const id = nextId++;
    streams.set(id, { onValue, onExit });
    send({
      _tag: "Request",
      id,
      tag,
      payload,
      traceId: "0".repeat(32),
      spanId: "0".repeat(16),
      sampled: true,
      headers: [],
    });
    return {
      id,
      interrupt() {
        if (ws.readyState === WebSocket.OPEN) send({ _tag: "Interrupt", requestId: id });
      },
    };
  }

  return { ws, ready: open, request, stream, close: () => ws.close() };
}

/** What an `ortresd --without-node` refused from `since` on: calls, and what its threads needed. */
function refusals(home, since) {
  const log = NodePath.join(home, "userdata", "logs", "ortresd-rpc.ndjson");
  const lines = NodeFS.existsSync(log) ? NodeFS.readFileSync(log, "utf8").split("\n") : [];
  const calls = lines
    .filter(Boolean)
    .map((line) => JSON.parse(line))
    .filter(({ t, o, r }) => t >= since && o === "failed" && typeof r === "string")
    .map(({ m, r }) => `${m} (${r})`);
  try {
    return [...calls, ...threadRefusals(home, since)];
  } catch (error) {
    // This only explains a failure and must not be one, as after a crash.
    return [...calls, `the database of the threads cannot be read: ${error.message}`];
  }
}

/** The server runs, but Node kept the threads. */
export class NoTakeover extends Error {
  constructor(logs) {
    super(`ortresd did not take over the threads\n${logs}`);
    this.reason = /ORTRES_RUST_ORCHESTRATOR has no effect[^\n"]*/.exec(logs)?.[0];
  }
}

/** `ortresd --without-node` of a build in which nobody can sign in. */
export class SignInShut extends Error {
  constructor() {
    super(
      "Sign-in is shut in this ortresd (OPENER is None in rust/crates/ortresd/src/auth/owner.rs), so nothing can be tested without Node: pass a build in which it is open.",
    );
  }
}

/**
 * With `options.mtls` the server asks its clients for a certificate, and has no `client` here.
 * With `options.signIn: false` it has none either, nor a token. `options.tmp` and `options.port`
 * are those of an earlier server, for a restart with what that one stored.
 */
export async function startBackend(options) {
  const { backend, repoRoot, ortresdPath } = options;
  const startedAt = Date.now();
  const timeoutMs = options.startupTimeoutMs ?? 60_000;
  // Git answers with the long name of a Windows folder, which is the one to mask.
  const tmp =
    options.tmp ??
    NodeFS.realpathSync.native(
      NodeFS.mkdtempSync(NodePath.join(NodeOS.tmpdir(), `ortres-scenarios-${backend}-`)),
    );
  const home = NodePath.join(tmp, "home");
  const prepared = options.prepare?.(tmp);
  // With `null` the home stays as it is, which is empty at the first start.
  const isNew = !NodeFS.existsSync(NodePath.join(home, "userdata"));
  if (prepared?.settings !== null && (prepared?.settings !== undefined || isNew)) {
    writeSettings(home, prepared?.settings ?? replaySettings(repoRoot));
  }
  // A server that was stopped by force leaves its address behind.
  NodeFS.rmSync(NodePath.join(home, "userdata", "server-runtime.json"), { force: true });
  // The name of a browser's cookie depends on the port.
  const port = options.port ?? (await reservePort());
  const env = keepClosed(sanitizedEnv({ ...offlineEnv(tmp), ...prepared?.env }), {
    throughProxy: backend !== "node",
  });
  const withoutNode = backend === "without-node";
  const besideNode = backend !== "node" && !withoutNode;
  if (besideNode && options.rustOrchestrator) env.ORTRES_RUST_ORCHESTRATOR = "1";
  const rustAuth = besideNode && options.rustAuth === true;
  if (rustAuth) env.ORTRES_RUST_AUTH = "1";
  const flags = ["--base-dir", home, "--port", String(port), "--host", "127.0.0.1", "--no-browser"];
  if (options.mtls) flags.push("--mtls");
  if (backend !== "node" && (ortresdPath === undefined || !NodeFS.existsSync(ortresdPath))) {
    throw new Error(`ortresd binary not found at ${ortresdPath}`);
  }
  let child;
  let ortresd;
  const { desktopHost } = options;
  if (backend === "node" && desktopHost) {
    ({ server: child } = await spawnAsDesktop({ repoRoot, env, home, port, desktopHost }));
  } else if (backend === "node" || backend === "t3") {
    const entry = options.nodeEntry ?? nodeBin;
    child = NodeChildProcess.spawn(process.execPath, [entry, ...flags], {
      cwd: repoRoot,
      env:
        backend === "t3" ? { ...env, ORTRES_ORTRESD: "1", ORTRES_ORTRESD_PATH: ortresdPath } : env,
      // The channel a service launcher has to the server it started.
      stdio: ["ignore", "pipe", "pipe", ...(options.launcher ? ["ipc"] : [])],
      windowsHide: true,
      detached: NodePath.sep !== "\\",
    });
  } else if (backend === "ortresd") {
    child = NodeChildProcess.spawn(
      ortresdPath,
      ["--node", process.execPath, "--node-entry", nodeBin, ...flags],
      {
        cwd: repoRoot,
        env,
        stdio: ["ignore", "pipe", "pipe"],
        windowsHide: true,
        detached: NodePath.sep !== "\\",
      },
    );
  } else if (withoutNode) {
    if (prepared?.staticDir) flags.push("--static-dir", prepared.staticDir);
    child = NodeChildProcess.spawn(ortresdPath, ["--without-node", ...flags], {
      cwd: repoRoot,
      env: {
        ...env,
        ...witnessNode(tmp, env),
        ...(options.jsHelper ? { ORTRES_JS_HELPER_PATH: options.jsHelper } : {}),
      },
      stdio: ["ignore", "pipe", "pipe"],
      windowsHide: true,
      detached: NodePath.sep !== "\\",
    });
  } else if (backend === "desktop") {
    const input = { repoRoot, ortresdPath, env, home, port, desktopHost };
    ({ server: child, ortresd } = await spawnAsDesktop(input));
  } else {
    throw new Error(`Unknown backend: ${backend}`);
  }

  let logs = "";
  let startupLink;
  let refuseSignIn;
  const signInShut = new Promise((_, reject) => {
    refuseSignIn = () => reject(new SignInShut());
  });
  signInShut.catch(() => {});
  const append = (label, data) => {
    const raw = String(data);
    if (withoutNode && raw.includes("Nobody can sign in here yet")) refuseSignIn();
    startupLink ??= /pairingUrl: (\S+)/.exec(raw)?.[1];
    const text = raw.replace(/(#token=)[^\s"]+/g, "$1<token>");
    logs = `${logs}${label}: ${text}`.slice(-40_000);
    if (options.verbose) process.stderr.write(`[${backend}${label}] ${text}`);
  };
  child.stdout.on("data", (data) => append("", data));
  child.stderr.on("data", (data) => append("!", data));
  ortresd?.stderr.on("data", (data) => append("!", data));

  const exited = new Promise((resolve) => {
    child.once("exit", (code, signal) => resolve({ code, signal }));
  });

  const ortresdExited =
    ortresd === undefined
      ? Promise.resolve(true)
      : new Promise((resolve) => ortresd.once("exit", () => resolve(true)));

  const lookForNode = ({ isStarted = false } = {}) => {
    if (!withoutNode) return;
    const running = processesUnder([child.pid]);
    if (isStarted && !running.some(({ pid }) => pid === child.pid)) {
      throw new Error("The processes of this system could not be listed");
    }
    for (const found of nodeServers(tmp, running)) options.nodeSeen?.add(found);
  };

  const assertPublicPort = (published) => {
    if (new URL(published).port === String(port)) return;
    throw new Error(`${backend} published ${published}, not its public port ${port}\n${logs}`);
  };

  try {
    const runtime = await Promise.race([
      waitForRuntime(home, timeoutMs),
      exited.then(({ code, signal }) => {
        throw new Error(
          `${backend} exited before listening (code ${code}, signal ${signal})\n${logs}`,
        );
      }),
      signInShut,
    ]);
    assertPublicPort(runtime.origin);
    lookForNode({ isStarted: true });
    // Node keeps the threads when ortresd cannot run them, and every flow would pass all the same.
    const taken = NodePath.join(home, "userdata", "orchestration-backups", "current.json");
    if (besideNode && options.rustOrchestrator && !NodeFS.existsSync(taken)) {
      throw new NoTakeover(logs);
    }
    if (rustAuth || withoutNode) assertSignInTaken(home, logs);
    if (backend === "t3") {
      if (logs.includes("Running without Ortres's Rust server")) {
        throw new Error(`t3 runs without ortresd\n${logs}`);
      }
    }
    const { origin } = runtime;
    const signsIn = options.signIn !== false;
    const signIn = async () => {
      if (!withoutNode) return issueToken(repoRoot, home, env, timeoutMs);
      try {
        return await issueToken(repoRoot, home, env, 10_000, [ortresdPath, "--without-node"]);
      } catch (error) {
        // The flows of the commands fail by themselves, and the others can still show something.
        console.error(`No \`t3 auth\` beside ortresd, so its link signs in: ${error.message}`);
        return exchangeLink(origin, () => startupLink, timeoutMs);
      }
    };
    const token = options.token ?? (signsIn ? await signIn() : undefined);
    const connect = async () => {
      const started = Date.now();
      let ticket;
      let lastError = "";
      while (Date.now() - started < timeoutMs) {
        try {
          const response = await fetch(`${origin}/api/auth/websocket-ticket/rpc`, {
            method: "POST",
            headers: { authorization: `Bearer ${token}` },
          });
          if (response.ok) {
            const body = await response.json();
            if (typeof body.ticket === "string") {
              ticket = body.ticket;
              break;
            }
          }
          lastError = `HTTP ${response.status}: ${(await response.text()).slice(0, 200)}`;
        } catch (error) {
          lastError = String(error);
        }
        await sleep(100);
      }
      if (ticket === undefined) {
        throw new Error(`${backend} did not issue a WebSocket ticket: ${lastError}\n${logs}`);
      }
      if (backend === "desktop") assertPublicPort(pairingOrigin(repoRoot, home, env));
      const wsUrl = new URL(origin);
      wsUrl.protocol = wsUrl.protocol === "https:" ? "wss:" : "ws:";
      wsUrl.pathname = "/ws";
      wsUrl.search = `?orchestrationProtocol=2&wsTicket=${encodeURIComponent(ticket)}`;
      const opened = createRpcClient(wsUrl.toString());
      await opened.ready;
      return opened;
    };
    // With mTLS a flow shows its own certificates.
    const client = options.mtls || !signsIn ? undefined : await connect();

    return {
      backend,
      origin,
      tmp,
      home,
      port,
      token,
      client,
      child,
      logs: () => logs,
      /** The link this server printed for its owner. It holds a pairing code. */
      startupLink: () => startupLink,
      refusals: (since) => refusals(home, since),
      processes: () => descendants([child.pid, ortresd?.pid]),
      isRunning: () => child.exitCode === null && child.signalCode === null,
      /** The server with all that it started, each with the memory that is its own. */
      memory: () => ({ root: child.pid, processes: processesUnder([child.pid, ortresd?.pid]) }),
      /** `hard` leaves the server no moment to put anything in order, as a crash does. */
      async stop({ keep = options.keep, hard = false } = {}) {
        if (child.exitCode === null && child.signalCode === null) lookForNode();
        client?.close();
        if (hard) killHard([child.pid, ortresd?.pid]);
        else killTree(child);
        const limit = keep ? 15_000 : 5000;
        const ended = await Promise.race([exited, sleep(limit)]);
        // It ends by itself once the server's output does. A signal while it stops its agents
        // would cut that short.
        const ortresdEnded = await Promise.race([ortresdExited, sleep(limit)]);
        killTree(ortresd);
        if (keep && (ended === undefined || ortresdEnded === undefined)) {
          throw new Error(`${backend} did not stop\n${logs}`);
        }
        if (backend === "t3") await waitForOrtresdExit(home);
        if (withoutNode) for (const one of refusals(home, startedAt)) options.refused?.add(one);
        if (!keep) {
          try {
            NodeFS.rmSync(tmp, { recursive: true, force: true });
          } catch {}
        }
      },
      /**
       * Kills ortresd alone, or the server where there is none, runs `meanwhile` beside what is
       * left, and ends that too. The home stays for the next server.
       */
      async crash(meanwhile) {
        lookForNode();
        const before = processesUnder([child.pid, ortresd?.pid]);
        const front =
          backend === "t3"
            ? before.find(({ parent, name }) => parent === child.pid && name.includes(ortresdPath))
            : { pid: (ortresd ?? child).pid };
        if (front === undefined) throw new Error("No ortresd runs under this t3");
        process.kill(front.pid, "SIGKILL");
        // Those with another parent now, but not one that got the number of a process that ended.
        const left = () =>
          processesUnder(before.map(({ pid }) => pid)).filter((now) =>
            before.some(({ pid, name }) => pid === now.pid && name === now.name),
          );
        const endRest = async () => {
          client?.close();
          for (const { pid } of left()) killOne(pid);
          const started = Date.now();
          while (left().length > 0) {
            if (Date.now() - started > 15_000) throw new Error(`${backend} did not end`);
            await sleep(100);
          }
          // `t3` had time to note the crash if finding the rest took long, as on Windows. After two
          // of those it runs without ortresd, and a flow may kill it more often than that.
          if (backend === "t3") {
            NodeFS.rmSync(NodePath.join(home, "userdata", "ortresd-server.json"), { force: true });
          }
        };
        await meanwhile().finally(endRest);
      },
    };
  } catch (error) {
    killTree(child);
    killTree(ortresd);
    if (!options.keep) {
      try {
        NodeFS.rmSync(tmp, { recursive: true, force: true });
      } catch {}
    }
    throw error;
  }
}

/** Kills `roots` and what they started, all at once. */
function killHard(roots) {
  for (const { pid } of processesUnder(roots)) killOne(pid);
}

function killOne(pid) {
  try {
    process.kill(pid, "SIGKILL");
  } catch (error) {
    // It ended with the one that started it.
    if (error.code !== "ESRCH") throw error;
  }
}

/** The processes that still run under `roots`, for the report of a flow that failed. */
const descendants = (roots) =>
  processesUnder(roots).map(
    ({ pid, parent, name }) => `${pid} under ${parent}: ${name.slice(0, 300)}`,
  );

function processesUnder(roots) {
  const [command, args] =
    NodePath.sep === "\\"
      ? [
          "powershell.exe",
          [
            "-NoProfile",
            "-Command",
            "Get-CimInstance Win32_Process | ForEach-Object { " +
              "'{0} {1} {2} {3} {4}: {5}' -f $_.ProcessId, $_.ParentProcessId, " +
              "$_.PrivatePageCount, $_.WorkingSetSize, $_.Name, $_.CommandLine }",
          ],
        ]
      : ["ps", ["-A", "-o", "pid=,ppid=,rss=,rss=,args="]];
  const { stdout } = NodeChildProcess.spawnSync(command, args, {
    encoding: "utf8",
    timeout: 30_000,
    windowsHide: true,
  });
  const all = `${stdout ?? ""}`.split(/\r?\n/).flatMap((line) => {
    const [, pid, parent, memory, resident, name] =
      /^\s*(\d+)\s+(\d+)\s+(\d+)\s+(\d+)\s+(.*)$/.exec(line) ?? [];
    if (pid === undefined) return [];
    const [bytes, inRam] = [Number(memory), Number(resident)];
    return [{ pid: Number(pid), parent: Number(parent), memory: bytes, resident: inRam, name }];
  });
  const found = new Set(roots.filter((pid) => pid !== undefined));
  for (let size = 0; size !== found.size;) {
    size = found.size;
    for (const { pid, parent } of all) if (found.has(parent)) found.add(pid);
  }
  return all.filter(({ pid }) => found.has(pid));
}

/** The worktrees of several folders share one that is named after the server's home and its path. */
const TASK_FOLDER = /(worktrees[\\/]+)ortres-scenarios-[^\\/]+([\\/]+[^\\/]+)-[0-9a-f]{16}/g;

/** Puts names in the place of paths that differ from run to run. */
export function createPathMask(replacements) {
  const escaped = (value) => JSON.stringify(value).slice(1, -1);
  const replacementsSorted = [...replacements]
    .filter(([, value]) => typeof value === "string" && value.length > 0)
    .flatMap(([name, value]) => [
      [value, `<${name}>`],
      [value.replaceAll("\\", "/"), `<${name}>`],
      [escaped(value), `<${name}>`],
      // A path that a message quotes, in a record that is JSON itself.
      [escaped(escaped(value)), `<${name}>`],
    ])
    .sort((a, b) => b[0].length - a[0].length);
  return (value) => {
    let text = value;
    for (const [from, to] of replacementsSorted) {
      if (from.length > 0) text = text.split(from).join(to);
    }
    return text.replace(TASK_FOLDER, "$1<TASK>$2");
  };
}

export function createNormalizer(replacements) {
  const interned = new Map();
  const maskPaths = createPathMask(replacements);

  const intern = (prefix, value) => {
    if (!interned.has(value)) interned.set(value, `<${prefix}:${interned.size + 1}>`);
    return interned.get(value);
  };

  const normalizeString = (value) => {
    let text = maskPaths(value);
    text = text.replace(/\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?Z/g, "<TIME>");
    text = text.replace(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/gi, (match) =>
      intern("ID", match.toLowerCase()),
    );
    return text;
  };

  const walk = (value, key) => {
    if (typeof value === "string") return normalizeString(value);
    if (typeof value === "number") {
      if (key === "pid" || key === "checkedAt" || key === "generatedAt" || key === "scannedAt") {
        return "<VOLATILE>";
      }
      return value;
    }
    if (Array.isArray(value)) return value.map((item) => walk(item));
    if (value !== null && typeof value === "object") {
      const result = {};
      // Node and ortresd may order the keys differently, which must not change the numbers.
      for (const childKey of Object.keys(value).sort()) {
        result[childKey] = walk(value[childKey], childKey);
      }
      return result;
    }
    return value;
  };

  return (value) => walk(value);
}

export function unwrapExit(exit, label) {
  if (exit?._tag === "Success") return exit.value;
  const reasons = exit?.cause ?? [];
  const detail = reasons
    .map((reason) =>
      reason._tag === "Fail"
        ? JSON.stringify(reason.error)
        : reason._tag === "Die"
          ? JSON.stringify(reason.defect)
          : reason._tag,
    )
    .join(", ");
  throw new Error(`${label} failed: ${detail}`);
}

export function deepEqual(a, b) {
  if (Object.is(a, b)) return true;
  if (typeof a !== typeof b) return false;
  if (Array.isArray(a) || Array.isArray(b)) {
    if (!Array.isArray(a) || !Array.isArray(b) || a.length !== b.length) return false;
    return a.every((item, index) => deepEqual(item, b[index]));
  }
  if (a !== null && b !== null && typeof a === "object") {
    const aKeys = Object.keys(a).sort();
    const bKeys = Object.keys(b).sort();
    if (!deepEqual(aKeys, bKeys)) return false;
    return aKeys.every((key) => deepEqual(a[key], b[key]));
  }
  return false;
}

/** Until the agent answered, its list holds only "Default", and flows would show who is faster. */
export async function replayModels(client) {
  const deadline = Date.now() + 30_000;
  for (;;) {
    const { providers } = unwrapExit(
      await client.request("server.getConfig", {}),
      "server.getConfig",
    );
    const replay = providers.find((one) => one.instanceId === "devReplay");
    if (replay?.models.some(({ slug }) => slug === "multi-turn")) return;
    if (Date.now() > deadline) throw new Error("The replay agent never listed its models");
    await sleep(50);
  }
}
