import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import { createProject, getProjection, makeIds } from "./flows.mjs";
import { createPathMask, sleep } from "./harness.mjs";

export const IMPORT = "server.importAcpRegistrySession";
const PROFILES = ["storied", "bare", "forgetful"];
const FIXTURES = "rust/fixtures/golden";

/** Fake ACP agents that can load a session, cannot, and lost its history, and an agent of another kind. */
export function prepareAgents(tmp, repoRoot) {
  const program = NodePath.join(repoRoot, FIXTURES, "server.acpRegistryManagement/agent.cjs");
  const instances = PROFILES.map((profile) => {
    const folder = NodePath.join(tmp, `agent-${profile}`);
    NodeFS.mkdirSync(folder, { recursive: true });
    const commandArgs = [program, profile, folder];
    const config = { source: "local", commandPath: process.execPath, commandArgs };
    return [profile, { driver: "acpRegistry", enabled: true, config }];
  });
  const nowhere = { binaryPath: NodePath.join(tmp, "no-codex") };
  return {
    settings: {
      projectSettingsFolded: true,
      defaultModelSelection: { instanceId: "storied", model: "default" },
      providerInstances: {
        ...Object.fromEntries(instances),
        other: { driver: "codex", enabled: false, config: nowhere },
      },
    },
  };
}

/** Only an agent's probe says that it can load a session. */
async function waitForProbes(client, projectId) {
  const deadline = Date.now() + 120_000;
  for (const instanceId of PROFILES.filter((profile) => profile !== "bare")) {
    for (;;) {
      const listed = await client.request("server.listAcpRegistrySessions", {
        instanceId,
        projectId,
      });
      if (!JSON.stringify(listed).includes("does not advertise")) break;
      if (Date.now() > deadline) throw new Error(`No probe: ${JSON.stringify(listed)}`);
      await sleep(250);
    }
  }
}

/** Makes a project on the server, sends it the recorded cases and gives the answer of each. */
export async function answerCases({ client, tmp }, repoRoot) {
  const ids = makeIds();
  const { projectId } = ids;
  const workspace = NodePath.join(tmp, "workspace");
  NodeFS.mkdirSync(workspace, { recursive: true });
  await createProject(client, ids, workspace, "Imports");
  await waitForProbes(client, projectId);
  const cases = JSON.parse(
    NodeFS.readFileSync(NodePath.join(repoRoot, FIXTURES, IMPORT, "cases.json"), "utf8"),
  );
  const mask = createPathMask([
    ["TMP", tmp],
    ["REPO", repoRoot],
  ]);
  const answers = [];
  for (const { name, payload } of cases) {
    const sent = JSON.parse(JSON.stringify(payload).replaceAll("<project>", projectId));
    const exit = await client.request(IMPORT, sent);
    const answer = exit._tag === "Success" ? { ok: exit.value } : { err: exit.cause };
    const text = mask(JSON.stringify(answer)).replaceAll(projectId, "<project>");
    answers.push({ name, payload, exit: JSON.parse(text) });
  }
  return answers;
}

export const acpImportFlow = {
  name: "acp-session-import",
  threads: true,
  async run({ startPeer, repoRoot }, record) {
    const server = await startPeer({ prepare: (tmp) => prepareAgents(tmp, repoRoot) });
    try {
      const answers = await answerCases(server, repoRoot);
      for (const { name, exit } of answers) record(`import.${name}`, exit);

      for (const { name, exit } of answers.filter(({ exit }) => exit.ok?.imported)) {
        const projection = await getProjection(server.client, exit.ok.threadId);
        const { thread, turnItems } = projection;
        record(`import.${name}.thread`, {
          title: thread.title,
          historyOrigin: thread.historyOrigin ?? null,
          runtimeMode: thread.runtimeMode,
          modelSelection: thread.modelSelection,
          items: turnItems.map(({ type, runId, text }) => ({ type, runId, text })),
        });
      }
    } finally {
      await server.stop();
    }
  },
};
