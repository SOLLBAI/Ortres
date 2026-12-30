// Records in node.ndjson Node's raw answers to the ACP session and provider methods, over the fake agent beside
// this file, and in imported.sql the rows of the threads that `import.*` made. It starts a server of its own on an empty base folder, with that as its home too.
// Usage: node record.mjs <checkout with node_modules> <empty folder> <port>
import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";
import * as NodeSqlite from "node:sqlite";

import { closeWorld, keepClosed } from "../../../tools/scenarios/closed-world.mjs";

const [checkout, root, port] = process.argv.slice(2);
const here = import.meta.dirname;
const base = NodePath.join(root, "base");
const workspace = NodePath.join(root, "workspace");
const home = NodePath.join(root, "home");
for (const folder of [base, workspace, home]) NodeFS.mkdirSync(folder, { recursive: true });
const PROFILES = ["full", "bare", "auth", "broken", "exits", "forgetful"];
const providerInstances = Object.fromEntries(
  PROFILES.map((profile) => {
    const folder = NodePath.join(root, `agent-${profile}`);
    NodeFS.mkdirSync(folder, { recursive: true });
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
  JSON.stringify({ providerInstances }),
);

closeWorld();
const given = { ...process.env };
Object.assign(given, { HOME: home, USERPROFILE: home, ORTRES_HOME: base });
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
  socket.addEventListener("message", (event) => {
    for (const line of String(event.data).split("\n").filter(Boolean)) {
      const message = JSON.parse(line);
      if (message._tag === "Ping") socket.send(JSON.stringify({ _tag: "Pong" }));
      if (message._tag === "Exit") waiting.get(message.requestId)?.(message.exit);
    }
  });
  await new Promise((resolve, reject) => {
    socket.addEventListener("open", resolve);
    socket.addEventListener("error", reject);
  });
  let next = 0;
  return (tag, payload) => {
    const id = String(++next);
    socket.send(JSON.stringify({ _tag: "Request", id, tag, payload, headers: [] }));
    return new Promise((resolve) => waiting.set(id, resolve));
  };
}

try {
  const call = await connect();
  const created = await call("projects.createNew", { name: "Recorded" });
  if (created._tag !== "Success") throw new Error(JSON.stringify(created));
  const { projectId, workspaceRoot } = created.value;
  // Only an agent's probe says what the agent can do, and each change of a provider starts one.
  const probed = async (instanceId) => {
    for (let attempt = 0; ; attempt++) {
      const listed = await call("server.listAcpRegistrySessions", { instanceId, projectId });
      if (!JSON.stringify(listed).includes("does not advertise")) return;
      if (attempt > 120) throw new Error(`no probe: ${JSON.stringify(listed)}`);
      await sleep(1000);
    }
  };
  for (const instanceId of ["full", "auth", "broken", "exits", "forgetful"])
    await probed(instanceId);
  const redact = (text) =>
    [
      [projectId, "<project>"],
      [workspaceRoot, "<workspace>"],
    ].reduce((redacted, [value, name]) => redacted.replaceAll(value, name), text);
  const lines = [];
  for (const { name, method, payload } of JSON.parse(
    NodeFS.readFileSync(NodePath.join(here, "cases.json"), "utf8"),
  )) {
    const sent = JSON.parse(JSON.stringify(payload).replaceAll("<project>", projectId));
    const exit = await call(method, sent);
    if (method.includes("AcpRegistryProvider") && !method.includes("list")) await probed("full");
    lines.push(redact(JSON.stringify({ name, method, payload: sent, exit })));
  }
  NodeFS.writeFileSync(NodePath.join(here, "node.ndjson"), `${lines.join("\n")}\n`);
  const database = new NodeSqlite.DatabaseSync(NodePath.join(base, "userdata", "statev2.sqlite"), {
    readOnly: true,
  });
  const literal = (value) =>
    typeof value === "string" ? `'${value.replaceAll("'", "''")}'` : String(value);
  const rows = [
    "projection_projects",
    "orchestration_v2_projection_threads",
    "orchestration_v2_projection_provider_threads",
  ].flatMap((table) =>
    database
      .prepare(`SELECT * FROM ${table}`)
      .all()
      .filter((row) => row.project_id === undefined || row.project_id === projectId)
      .map(
        (row) =>
          `INSERT INTO ${table} (${Object.keys(row).join(", ")}) VALUES (${Object.values(row)
            .map(literal)
            .join(", ")});`,
      ),
  );
  NodeFS.writeFileSync(NodePath.join(here, "imported.sql"), redact(`${rows.join("\n")}\n`));
} finally {
  server.kill();
}
