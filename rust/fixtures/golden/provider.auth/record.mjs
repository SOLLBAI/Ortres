// Records in node.ndjson Node's raw answers to the sign-in methods over the fake agent beside this
// file, each with the state `provider.auth.subscribe` then settles on. It starts a server of its own
// on an empty base folder, with that as its home too.
// Usage: node record.mjs <checkout with node_modules> <empty folder> <port>
import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import { closeWorld, keepClosed } from "../../../tools/scenarios/closed-world.mjs";

const [checkout, root, port] = process.argv.slice(2);
const here = import.meta.dirname;
const base = NodePath.join(root, "base");
const workspace = NodePath.join(root, "workspace");
const home = NodePath.join(root, "home");
for (const folder of [base, workspace, home]) NodeFS.mkdirSync(folder, { recursive: true });
const PROFILES = ["signin", "refuses", "bare"];
const providerInstances = Object.fromEntries(
  PROFILES.map((profile) => {
    const folder = NodePath.join(root, `agent-${profile}`);
    NodeFS.mkdirSync(folder, { recursive: true });
    // The probe of a signed-out agent does not say whether it can sign out.
    NodeFS.writeFileSync(NodePath.join(folder, "signed-in"), "");
    return [
      profile,
      {
        driver: "acpRegistry",
        enabled: true,
        config: {
          source: "local",
          commandPath: process.execPath,
          commandArgs: [NodePath.join(here, "agent.cjs"), profile, folder],
        },
      },
    ];
  }),
);
NodeFS.mkdirSync(NodePath.join(base, "userdata"), { recursive: true });
NodeFS.writeFileSync(
  NodePath.join(base, "userdata", "settings.json"),
  JSON.stringify({
    providerInstances: { ...providerInstances, codex: { driver: "codex", enabled: false } },
  }),
);

closeWorld();
const given = { ...process.env };
for (const name of Object.keys(given)) if (/^path$/i.test(name)) delete given[name];
// Without the command-line agents of this machine.
const PATH = NodePath.sep === "\\" ? "C:\\Windows\\System32" : "/usr/bin:/bin";
Object.assign(given, { HOME: home, USERPROFILE: home, ORTRES_HOME: base, PATH });
const env = keepClosed(given, { own: [root] });
const bin = NodePath.join(checkout, "apps/server/src/bin.ts");
const log = NodeFS.openSync(NodePath.join(root, "server.log"), "w");
const server = NodeChildProcess.spawn(
  process.execPath,
  [bin, "--base-dir", base, "--port", port, "--no-browser"],
  { cwd: workspace, env, stdio: ["ignore", log, log] },
);

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const origin = `http://127.0.0.1:${port}`;

async function connect() {
  for (let attempt = 0; ; attempt++) {
    const up = await fetch(origin).then(
      () => true,
      () => false,
    );
    if (up) break;
    if (attempt > 240) throw new Error("the server did not start");
    await sleep(500);
  }
  const issued = NodeChildProcess.execFileSync(
    process.execPath,
    [bin, "auth", "session", "issue", "--base-dir", base, "--token-only"],
    { env, encoding: "utf8" },
  );
  const response = await fetch(`${origin}/api/auth/websocket-ticket/rpc`, {
    method: "POST",
    headers: { authorization: `Bearer ${issued.trim().split("\n").at(-1).trim()}` },
  });
  if (!response.ok) throw new Error(`ticket: ${response.status}`);
  const { ticket } = await response.json();
  const socket = new WebSocket(
    `ws://127.0.0.1:${port}/ws?orchestrationProtocol=2&wsTicket=${encodeURIComponent(ticket)}`,
  );
  const waiting = new Map();
  const watched = new Map();
  socket.addEventListener("message", (event) => {
    for (const line of String(event.data).split("\n").filter(Boolean)) {
      const message = JSON.parse(line);
      if (message._tag === "Ping") socket.send(JSON.stringify({ _tag: "Pong" }));
      if (message._tag === "Chunk") {
        watched.get(message.requestId).value = message.values.at(-1);
        socket.send(JSON.stringify({ _tag: "Ack", requestId: message.requestId }));
      }
      if (message._tag === "Exit") waiting.get(message.requestId)?.(message.exit);
    }
  });
  await new Promise((resolve, reject) => {
    socket.addEventListener("open", resolve);
    socket.addEventListener("error", reject);
  });
  let next = 0;
  const send = (tag, payload) => {
    const id = String(++next);
    socket.send(JSON.stringify({ _tag: "Request", id, tag, payload, headers: [] }));
    return id;
  };
  return {
    call: (tag, payload) => new Promise((resolve) => waiting.set(send(tag, payload), resolve)),
    /** The newest value of a stream. */
    watch: (tag, payload) => {
      const latest = {};
      watched.set(send(tag, payload), latest);
      return latest;
    },
  };
}

try {
  const { call, watch } = await connect();
  const until = async (what, holds) => {
    for (let attempt = 0; !(await holds()); attempt++) {
      if (attempt > 600) throw new Error(`waited too long for ${what}`);
      await sleep(100);
    }
  };
  const states = Object.fromEntries(
    PROFILES.map((instanceId) => [instanceId, watch("provider.auth.subscribe", { instanceId })]),
  );
  // Only an agent's probe says whether the agent can sign out.
  const probed = (instanceId) =>
    until(`the probe of ${instanceId}`, async () => {
      const config = await call("server.getConfig", {});
      const provider = config.value.providers.find((one) => one.instanceId === instanceId);
      return provider?.auth.canLogout === true;
    });
  for (const instanceId of PROFILES)
    await until(`the methods of ${instanceId}`, () => states[instanceId].value?.methods);
  let flowId = "";
  const lines = [];
  const cases = JSON.parse(NodeFS.readFileSync(NodePath.join(here, "cases.json"), "utf8"));
  for (const { name, method, payload, until: phase, output, message } of cases) {
    const sent = JSON.parse(JSON.stringify(payload).replaceAll("<flow>", flowId));
    if (method === "server.logoutAcpRegistry" && ["signin", "refuses"].includes(sent.instanceId))
      await probed(sent.instanceId);
    const exit = await call(method, sent);
    if (exit.value?.flowId) flowId = exit.value.flowId;
    const line = { name, method, payload, exit };
    if (phase !== undefined) {
      const latest = states[payload.instanceId];
      await until(
        `${name}: ${phase}`,
        () =>
          latest.value?.phase === phase &&
          (message === undefined || latest.value.message === message) &&
          (output === undefined || latest.value.interaction.output.includes(output)),
      );
      line.state = latest.value;
    }
    const text = JSON.stringify(line, (key, value) => {
      if (key === "expiresAt" && value !== null) return "<expires>";
      if (value?.type === "terminal" && "output" in value)
        return { ...value, output: "<output>", outputOffset: 0 };
      return value;
    });
    lines.push(flowId === "" ? text : text.replaceAll(flowId, "<flow>"));
  }
  NodeFS.writeFileSync(NodePath.join(here, "node.ndjson"), `${lines.join("\n")}\n`);
} finally {
  server.kill();
}
