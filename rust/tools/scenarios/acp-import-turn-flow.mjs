import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import { IMPORT } from "./acp-import-flow.mjs";
import { createProject, getProjection, makeIds, waitForRun } from "./flows.mjs";
import { makeGitRepository, sleep, unwrapExit } from "./harness.mjs";

const AGENT = "historian";
const SESSION = "earlier";

function prepareAgent(tmp, repoRoot) {
  const program = NodePath.join(repoRoot, "rust/tools/scenarios/fake-acp-history.mjs");
  const commandArgs = [program, NodePath.join(tmp, "requests.ndjson")];
  const config = { source: "local", commandPath: process.execPath, commandArgs };
  return {
    settings: {
      projectSettingsFolded: true,
      defaultModelSelection: { instanceId: AGENT, model: "default" },
      providerInstances: { [AGENT]: { driver: "acpRegistry", enabled: true, config } },
    },
  };
}

/** The sessions of the agent, once its probe has said that it can list them. */
async function listSessions(client, projectId) {
  const deadline = Date.now() + 120_000;
  for (;;) {
    const input = { instanceId: AGENT, projectId };
    const listed = await client.request("server.listAcpRegistrySessions", input);
    if (listed._tag === "Success") return listed.value.sessions;
    const isEarly = JSON.stringify(listed).includes("does not advertise");
    if (!isEarly || Date.now() > deadline) return unwrapExit(listed, "listAcpRegistrySessions");
    await sleep(250);
  }
}

/** What the agent was asked about sessions; a probe makes some that no thread has. */
function takeRequests(tmp, seen) {
  const log = NodeFS.readFileSync(NodePath.join(tmp, "requests.ndjson"), "utf8");
  const requests = log
    .split("\n")
    .filter((line) => line !== "")
    .map((line) => JSON.parse(line));
  return requests.splice(seen.count, (seen.count = requests.length));
}

async function runTurn(client, threadId, ordinal) {
  unwrapExit(
    await client.request("orchestration.dispatchCommand", {
      type: "message.dispatch",
      createdBy: "user",
      creationSource: "web",
      commandId: `import-turn-command-${ordinal}`,
      threadId,
      messageId: `import-turn-message-${ordinal}`,
      text: `Go on ${ordinal}`,
      attachments: [],
      dispatchMode: { type: "start_immediately" },
    }),
    "message.dispatch",
  );
  const run = await waitForRun(client, threadId, ordinal);
  if (run.status !== "completed") throw new Error(`Turn ${ordinal} ended as ${run.status}`);
}

function summarize({ thread, runs, turnItems }) {
  return {
    title: thread.title,
    historyOrigin: thread.historyOrigin ?? null,
    modelSelection: thread.modelSelection,
    runs: runs.map(({ ordinal, status }) => ({ ordinal, status })),
    items: turnItems.map(({ type, text }) => ({ type, text })),
  };
}

/** An agent that starts a new session answers a prompt all the same, so the thread cannot tell. */
function assertGoesOn(requests, prompts) {
  const about = (method) => requests.filter((request) => request.method === method);
  const sent = about("session/prompt").map(({ sessionId }) => sessionId);
  if (sent.length !== prompts || sent.some((sessionId) => sessionId !== SESSION)) {
    throw new Error(`The prompts went to ${JSON.stringify(sent)}`);
  }
}

export const acpImportTurnFlow = {
  name: "acp-session-import-turn",
  threads: true,
  async run({ startPeer, repoRoot }, record) {
    let server = await startPeer({ prepare: (tmp) => prepareAgent(tmp, repoRoot) });
    try {
      const { tmp, token } = server;
      const ids = makeIds();
      const seen = { count: 0 };
      await createProject(
        server.client,
        ids,
        makeGitRepository(NodePath.join(tmp, "workspace")),
        "Imports",
      );
      record("sessions", await listSessions(server.client, ids.projectId));
      const imported = unwrapExit(
        await server.client.request(IMPORT, {
          instanceId: AGENT,
          projectId: ids.projectId,
          sessionId: SESSION,
        }),
        IMPORT,
      );
      record("imported", { ...imported, threadId: typeof imported.threadId });
      const { threadId } = imported;
      record("thread.imported", summarize(await getProjection(server.client, threadId)));
      takeRequests(tmp, seen);

      await runTurn(server.client, threadId, 1);
      await runTurn(server.client, threadId, 2);
      record("thread.turns", summarize(await getProjection(server.client, threadId)));
      assertGoesOn(takeRequests(tmp, seen), 2);

      record(
        "sessions.after",
        (await listSessions(server.client, ids.projectId)).map(
          ({ sessionId, importedThreadId }) => ({
            sessionId,
            isThread: importedThreadId === threadId,
          }),
        ),
      );

      await server.stop({ keep: true });
      server = await startPeer({ tmp, token, prepare: () => ({ settings: null }) });
      await runTurn(server.client, threadId, 3);
      record("thread.restarted", summarize(await getProjection(server.client, threadId)));
      assertGoesOn(takeRequests(tmp, seen), 1);
    } finally {
      await server.stop();
    }
  },
};
