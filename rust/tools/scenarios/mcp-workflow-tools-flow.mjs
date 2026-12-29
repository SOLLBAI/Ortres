import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import { createProject, launchThread, makeIds } from "./flows.mjs";
import { createPathMask, makeGitRepository, sleep, unwrapExit } from "./harness.mjs";
import {
  AGENT,
  call,
  door,
  holderProvider,
  mintClient,
  noteNodeCalls,
} from "./mcp-endpoint-flow.mjs";
import { wordedHere } from "./mcp-protocol-flow.mjs";

const WAIT_MS = 60_000;

const DEFINITION = `
const { workflow, ask, stop } = T3;
export default workflow("asks", {
  version: 1,
  payload: Schema.Struct({ topic: Schema.String }),
  returns: Schema.String,
  asks: { approval: "Approval" },
}, Effect.fn(function* (input) {
  const answer = yield* ask("approve", {
    title: input.topic,
    choices: ["Yes", "No"],
    kind: "approval",
  });
  if (Option.isNone(answer) || answer.value.choice !== "Yes") return yield* stop("declined");
  return input.topic;
}));
`;

async function until(what, read) {
  const deadline = Date.now() + WAIT_MS;
  for (;;) {
    const found = await read();
    if (found) return found;
    if (Date.now() > deadline) throw new Error(`Timed out waiting for ${what}`);
    await sleep(50);
  }
}

/** Without its times and ids; the keys in the order the tool answers them. */
const settled = ({ run, steps }) => ({
  keys: { run: Object.keys(run), steps: steps.map((step) => Object.keys(step)) },
  workflow: run.workflow,
  title: run.title,
  status: run.status,
  detail: run.detail,
  result: run.result,
  steps: steps.map(({ name, kind, status, result }) => ({ name, kind, status, result })),
});

/**
 * `t3_workflow` as outside clients, from which it is not hidden, and `t3_workflow_stop` as a
 * running agent. ortresd answers them itself; a witness in Node says which calls reached Node.
 */
export const mcpWorkflowToolsFlow = {
  name: "mcp-workflow-tools",
  threads: true,
  async run({ startPeer, repoRoot }, record) {
    const ids = makeIds();
    let step = 500;
    const nextId = () =>
      ids.projectId.replace(/[0-9a-f]{12}$/, (step++).toString(16).padStart(12, "0"));
    let files;
    const server = await startPeer({
      prepare(folder) {
        files = {
          door: NodePath.join(folder, "door.json"),
          release: NodePath.join(folder, "release"),
          inNode: NodePath.join(folder, "node-calls.txt"),
        };
        return {
          env: noteNodeCalls(files.inNode),
          settings: {
            projectSettingsFolded: true,
            defaultModelSelection: AGENT,
            providerInstances: { [AGENT.instanceId]: holderProvider(repoRoot, files) },
          },
        };
      },
    });
    const { client } = server;
    const hasNode = server.backend !== "without-node";
    const takenOver =
      hasNode &&
      server.backend !== "node" &&
      NodeFS.existsSync(
        NodePath.join(server.home, "userdata", "orchestration-backups", "current.json"),
      );
    const mask = createPathMask([["TMP", server.tmp]]);
    const misplaced = [];
    let requests = 0;
    /** One `tools/call`, recorded as `as`; `node`: ortresd leaves it to Node. */
    const ask = async (who, name, args, { as, node = false } = {}) => {
      const id = ++requests;
      const answer = await who.session.post(call(id, name, args));
      const reached =
        NodeFS.existsSync(files.inNode) &&
        NodeFS.readFileSync(files.inNode, "utf8").includes(`${who.session.id} ${id} `);
      const goesToNode = takenOver ? node && !wordedHere(answer.body) : hasNode;
      if (reached !== goesToNode) {
        misplaced.push(`${as ?? name} (${who.name}): answered by ${reached ? "Node" : "ortresd"}`);
      }
      const body = answer.body.startsWith("{") ? JSON.parse(answer.body) : undefined;
      const result = body?.result ?? body?.error ?? answer.body;
      if (as !== undefined) record(`${as} (${who.name})`, { status: answer.status, result });
      return result.structuredContent;
    };
    const workflow = (who, args, options) => ask(who, "t3_workflow", args, options);

    try {
      const workspace = makeGitRepository(NodePath.join(server.tmp, "workspace-workflows"));
      await createProject(client, ids, workspace, "MCP workflows");
      const own = nextId();
      await launchThread(client, {
        commandId: nextId(),
        threadId: own,
        projectId: ids.projectId,
        title: "Caller",
        modelSelection: AGENT,
        initialMessage: { messageId: nextId(), text: "Hold the turn", attachments: [] },
      });
      await until("the agent", () => NodeFS.existsSync(files.door));
      const inside = JSON.parse(NodeFS.readFileSync(files.door, "utf8"));
      const agent = {
        name: "agent",
        session: await door({ url: inside.url, mask }, inside.authorization).open(),
      };
      const outside = async (name, access) => ({
        name,
        session: await door(
          { url: new URL("/mcp", server.origin).href, mask },
          await mintClient(repoRoot, server, access),
        ).open(),
      });
      const full = await outside("full", "full-access");
      const readOnly = await outside("read-only", "read-only");

      await workflow(full, { action: "list" }, { as: "off" });
      unwrapExit(
        await client.request("server.updateSettings", { patch: { workflowsEnabled: true } }),
        "server.updateSettings",
      );
      await until("the workflow definition to load", async () => {
        const saved = await client.request("workflows.saveDefinition", {
          name: "asks.ts",
          source: DEFINITION,
        });
        if (saved?._tag !== "Success" || !saved.value.changed) return false;
        if (saved.value.problems.length > 0) {
          throw new Error(`The definition is wrong: ${JSON.stringify(saved.value.problems)}`);
        }
        return true;
      });

      const start = {
        action: "start",
        workflow: "asks",
        idempotencyKey: "one",
        input: { topic: "Ship it?" },
      };
      await workflow(readOnly, start, { as: "start" });
      const { run } = await workflow(full, start);
      const { runId } = run;
      const reach = (status) =>
        until(`a run that is ${status}`, async () => {
          const read = await workflow(full, { action: "read", runId });
          return read.run.status === status && read;
        });
      record("read.waiting", settled(await reach("waiting")));
      const again = await workflow(full, start);
      record("start.again", again.run.runId === runId);
      const questions = await workflow(readOnly, { action: "questions", kind: "approval" });
      record(
        "questions",
        questions.questions.map(({ runId: of, askedAt: _, ...question }) => ({
          ...question,
          ours: of === runId,
        })),
      );
      await workflow(full, { action: "questions", kind: "other" }, { as: "questions.other" });
      const listed = await workflow(readOnly, { action: "list", status: "waiting" });
      record(
        "list.waiting",
        listed.runs.map((one) => one.runId === runId),
      );
      await workflow(full, { action: "list", tag: "none" }, { as: "list.tag" });
      await workflow(full, { action: "hooks" }, { as: "hooks" });
      await workflow(readOnly, { action: "hooks" }, { as: "hooks" });

      const signal = { action: "signal", value: { choice: "Yes" }, signalId: "yes" };
      await workflow(full, { ...signal, runId, workflow: "asks" }, { as: "signal.both" });
      await workflow(full, { ...signal, runId }, { as: "signal.half" });
      await workflow(full, { ...signal, runId, wait: "approve" }, { as: "signal" });
      record("read.completed", settled(await reach("completed")));

      const entry = { action: "store_set", key: "scenario: kept", value: { kept: null } };
      await workflow(full, entry, { as: "store_set" });
      await workflow(readOnly, { action: "store", key: "scenario:" }, { as: "store" });
      await workflow(full, { action: "store_delete", key: entry.key }, { as: "store_delete" });

      await workflow(full, { action: "read" }, { as: "read.noRun" });
      await workflow(full, { action: "read", runId: "nobody" }, { as: "read.unknown" });
      await workflow(full, { ...start, workflow: "nobody" }, { as: "start.unknown" });
      await workflow(full, { action: "list", status: "done" }, { as: "list.bad", node: true });
      await workflow(agent, { action: "list" }, { as: "hidden", node: true });

      const stop = { threadId: own, subagentId: "nobody" };
      await ask(agent, "t3_workflow_stop", stop, { as: "stop.nothing" });
      await ask(readOnly, "t3_workflow_stop", stop, { as: "stop" });
      await ask(agent, "t3_workflow_stop", { threadId: own }, { as: "stop.bad", node: true });
    } finally {
      NodeFS.writeFileSync(files.release, "");
      await server.stop();
    }
    // Were the witness to see nothing, ortresd would seem to have answered everything.
    if (server.backend === "node" && misplaced.length > 0) {
      throw new Error(`The witness missed calls: ${misplaced.join("; ")}`);
    }
    record("calls that ran in the wrong server", misplaced);
  },
};
