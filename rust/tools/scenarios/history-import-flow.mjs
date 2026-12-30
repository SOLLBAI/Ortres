// History import turned on, over made-up Codex and Claude histories in throwaway homes: scan, import
// one project and then the other, import again, a damaged file, and a restart. Nothing of this
// computer's own histories is read: the server only starts with every home inside its folder.
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import { createProject, getProjection, makeIds } from "./flows.mjs";
import { createPathMask, unwrapExit } from "./harness.mjs";

const SCAN = "agentSessions.scan";
const IMPORT = "agentSessions.import";
const HOMES = ["HOME", "USERPROFILE", "CODEX_HOME", "CLAUDE_CONFIG_DIR"];
const MINUTE = 60_000;

function homesOf(tmp) {
  const user = NodePath.join(tmp, "user");
  return {
    HOME: user,
    USERPROFILE: user,
    CODEX_HOME: NodePath.join(user, "codex-home"),
    CLAUDE_CONFIG_DIR: NodePath.join(user, "claude-home"),
    PI_CODING_AGENT_DIR: NodePath.join(user, "pi-home"),
  };
}

/** A home that is missing or outside the server's folder would be this computer's own. */
function requireThrowawayHomes(tmp, env) {
  for (const name of HOMES) {
    const value = env?.[name];
    if (value === undefined || !value.startsWith(NodePath.join(tmp, "user"))) {
      throw new Error(`history-import: ${name} must be a throwaway folder, not ${value}`);
    }
  }
}

const codexId = (n) => `0000000${n}-1111-7000-8000-000000000000`;
const claudeId = (n) => `0000000${n}-0000-4000-8000-000000000000`;

function writeHistory(file, lines, minutesAgo) {
  NodeFS.mkdirSync(NodePath.dirname(file), { recursive: true });
  const text = lines.map((line) => (typeof line === "string" ? line : JSON.stringify(line)));
  NodeFS.writeFileSync(file, `${text.join("\n")}\n`);
  const at = new Date(Date.now() - minutesAgo * MINUTE);
  NodeFS.utimesSync(file, at, at);
}

/** The records carry the same moment on both servers once times are masked. */
const moment = (minutesAgo) => new Date(Date.now() - minutesAgo * MINUTE).toISOString();

function codexSession(tmp, n, cwd, prompt, minutesAgo) {
  const file = NodePath.join(
    homesOf(tmp).CODEX_HOME,
    "sessions/2026/08/20",
    `rollout-2026-08-20T10-00-00-${codexId(n)}.jsonl`,
  );
  const timestamp = moment(minutesAgo);
  const message = (role, type, text) => ({
    timestamp,
    type: "response_item",
    payload: { type: "message", role, content: [{ type, text }] },
  });
  writeHistory(
    file,
    [
      { timestamp, type: "session_meta", payload: { id: codexId(n), cwd } },
      { timestamp, type: "event_msg", payload: { type: "user_message", message: prompt } },
      message("user", "input_text", prompt),
      message("assistant", "output_text", `Did ${prompt}`),
    ],
    minutesAgo,
  );
}

function claudeSession(tmp, n, cwd, prompt, minutesAgo, damage = []) {
  const file = NodePath.join(
    homesOf(tmp).CLAUDE_CONFIG_DIR,
    "projects",
    NodePath.basename(cwd),
    `${claudeId(n)}.jsonl`,
  );
  const timestamp = moment(minutesAgo);
  const sessionId = claudeId(n);
  writeHistory(
    file,
    [
      ...damage,
      { type: "user", cwd, sessionId, timestamp, message: { role: "user", content: prompt } },
      {
        type: "assistant",
        sessionId,
        timestamp,
        message: {
          role: "assistant",
          model: "claude-sonnet-4-6",
          content: [{ type: "text", text: `Done: ${prompt}` }],
        },
      },
    ],
    minutesAgo,
  );
}

const folderOf = (tmp, name) => NodePath.join(homesOf(tmp).HOME, "repos", name);

function prepare(tmp) {
  const env = homesOf(tmp);
  requireThrowawayHomes(tmp, env);
  const [app, other] = ["app", "other"].map((name) => {
    const folder = folderOf(tmp, name);
    NodeFS.mkdirSync(folder, { recursive: true });
    return folder;
  });
  codexSession(tmp, 1, app, "Codex in app", 40);
  claudeSession(tmp, 1, app, "Claude in app", 30);
  codexSession(tmp, 2, other, "Codex in other", 20);
  claudeSession(tmp, 2, other, "Claude in other", 10);
  const nowhere = { binaryPath: NodePath.join(tmp, "no-agent") };
  const settings = {
    projectSettingsFolded: true,
    enableAgentHistoryImport: true,
    defaultModelSelection: { instanceId: "codex", model: "gpt-6-luna" },
    providerInstances: {
      codex: { driver: "codex", enabled: true, config: nowhere },
      claudeAgent: { driver: "claudeAgent", enabled: true, config: nowhere },
    },
  };
  return { env, settings };
}

/** For a restart, which keeps the folder's settings and histories. */
function prepareAgain(tmp) {
  const env = homesOf(tmp);
  requireThrowawayHomes(tmp, env);
  return { env };
}

/**
 * Where ortresd runs the threads, the last `count` calls of each of these must end as `outcome`, or
 * all of them without one.
 */
function requireOutcomes({ backend, home }, outcome, count) {
  const taken = NodePath.join(home, "userdata/orchestration-backups/current.json");
  if (backend !== "without-node" && !NodeFS.existsSync(taken)) return;
  const log = NodeFS.readFileSync(NodePath.join(home, "userdata/logs/ortresd-rpc.ndjson"), "utf8");
  const entries = log
    .split("\n")
    .filter(Boolean)
    .map((line) => JSON.parse(line));
  for (const method of [SCAN, IMPORT]) {
    const all = entries.filter((entry) => entry.m === method).map((entry) => entry.o);
    const outcomes = count === undefined ? all : all.slice(-count);
    if (outcomes.length === 0 || outcomes.some((found) => found !== outcome)) {
      throw new Error(`${method} did not end as ${outcome}: ${outcomes.join(", ")}`);
    }
  }
}

export const historyImportFlow = {
  name: "history-import",
  threads: true,
  async run({ startPeer }, record) {
    let server = await startPeer({ prepare });
    const { tmp, token } = server;
    requireThrowawayHomes(tmp, homesOf(tmp));
    const mask = createPathMask([["TMP", tmp]]);
    const masked = (value) => JSON.parse(mask(JSON.stringify(value)));
    const call = async (method, payload) =>
      masked(unwrapExit(await server.client.request(method, payload), method));
    try {
      const ids = makeIds();
      const projects = { app: ids.projectId, other: ids.threadId };
      await createProject(server.client, ids, folderOf(tmp, "app"), "App");
      await createProject(
        server.client,
        { projectId: projects.other, projectCommandId: ids.launchCommandId },
        folderOf(tmp, "other"),
        "Other",
      );

      const threads = async (step, names) => {
        for (const threadId of names) {
          const { thread, turnItems } = await getProjection(server.client, threadId);
          record(`${step}.${threadId}`, {
            projectId: thread.projectId,
            title: thread.title,
            historyOrigin: thread.historyOrigin ?? null,
            modelSelection: thread.modelSelection,
            items: turnItems.map(({ type, runId, text }) => ({ type, runId, text })),
          });
        }
      };
      const app = [`import:codex:${codexId(1)}`, `import:claudeAgent:${claudeId(1)}`];

      record("scan", await call(SCAN, {}));
      record("import.app", await call(IMPORT, { projectId: projects.app }));
      await threads("imported", app);
      record("import.app.again", await call(IMPORT, { projectId: projects.app }));
      await threads("again", app);
      record("scan.after", await call(SCAN, {}));
      record("import.other", await call(IMPORT, { projectId: projects.other }));

      // Unreadable lines before a good session, a file of nothing readable, and a cut one.
      claudeSession(tmp, 3, folderOf(tmp, "app"), "After damage", 5, ["{not json", "", "[1,"]);
      writeHistory(
        NodePath.join(homesOf(tmp).CLAUDE_CONFIG_DIR, "projects/app", `${claudeId(4)}.jsonl`),
        ["\u0000\u0001 not a transcript", '{"type":"user","cwd":'],
        4,
      );
      writeHistory(
        NodePath.join(
          homesOf(tmp).CODEX_HOME,
          "sessions/2026/08/20",
          `rollout-2026-08-20T10-00-00-${codexId(5)}.jsonl.zst`,
        ),
        ["not zstd"],
        3,
      );
      record("damaged.scan", await call(SCAN, {}));
      record("damaged.import", await call(IMPORT, { projectId: projects.app }));
      await threads("damaged", [`import:claudeAgent:${claudeId(3)}`]);

      await server.stop({ keep: true });
      server = await startPeer({ tmp, token, prepare: prepareAgain });
      record("restart.scan", await call(SCAN, {}));
      record("restart.import.app", await call(IMPORT, { projectId: projects.app }));
      record("restart.import.other", await call(IMPORT, { projectId: projects.other }));
      await threads("restart", [...app, `import:claudeAgent:${claudeId(3)}`]);
      // The log is written beside the socket.
      await server.stop({ keep: true });
      requireOutcomes(server, "answered");

      // An instance whose home is saved as a secret. Beside Node only Node can read it, so ortresd
      // hands both methods back.
      server = await startPeer({ tmp, token, prepare: prepareAgain });
      const { providerInstances } = unwrapExit(
        await server.client.request("server.getSettings", {}),
        "server.getSettings",
      );
      const secretHome = folderOf(tmp, "secret-claude");
      NodeFS.mkdirSync(secretHome, { recursive: true });
      unwrapExit(
        await server.client.request("server.updateSettings", {
          patch: {
            providerInstances: {
              ...providerInstances,
              claudeSecret: {
                driver: "claudeAgent",
                enabled: true,
                config: providerInstances.claudeAgent.config,
                environment: [{ name: "CLAUDE_CONFIG_DIR", value: secretHome, sensitive: true }],
              },
            },
          },
        }),
        "server.updateSettings",
      );
      claudeSession(tmp, 6, folderOf(tmp, "app"), "Handed back", 1);
      record("handed.scan", await call(SCAN, {}));
      record("handed.import", await call(IMPORT, { projectId: projects.app }));
      await threads("handed", [`import:claudeAgent:${claudeId(6)}`]);
      await server.stop({ keep: true });
      const last = server.backend === "without-node" ? "answered" : "handed_back";
      requireOutcomes(server, last, 1);
    } finally {
      await server.stop();
    }
  },
};
