import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import { createProject, launchThread, makeIds } from "./flows.mjs";
import { createPathMask, makeGitRepository, replayModels, sleep, unwrapExit } from "./harness.mjs";
import {
  AGENT,
  call,
  door,
  holderProvider,
  mintClient,
  noteNodeCalls,
} from "./mcp-endpoint-flow.mjs";
import { wordedHere } from "./mcp-protocol-flow.mjs";

const ANSWERS = { instanceId: "devReplay", model: "multi-turn" };
const WAIT_MS = 60_000;
/** Ids made from a random one. */
const TASK_ID = /scheduled-task:[^"\\\s]+/gu;
const NEXT_RUN = /(\\*"nextRunAt\\*":)\\*"[^"\\]*\\*"/gu;

/** An id inside an encoded one, where the runner's own mask does not see it. */
const ENCODED_ID = /mcp%3A[0-9a-f-]{36}/gu;

const even = (value) =>
  JSON.parse(
    JSON.stringify(value)
      .replace(TASK_ID, "<TASK>")
      .replace(NEXT_RUN, "$1null")
      .replace(ENCODED_ID, "mcp%3A<ID>"),
  );

async function until(what, read) {
  const deadline = Date.now() + WAIT_MS;
  for (;;) {
    const found = await read();
    if (found) return found;
    if (Date.now() > deadline) throw new Error(`Timed out waiting for ${what}`);
    await sleep(50);
  }
}

/**
 * `schedule_task` as a running agent and as outside clients, and launches that name a model, with
 * what they saved read back. ortresd answers them itself; a witness in Node says which calls
 * reached Node.
 */
export const mcpScheduleToolsFlow = {
  name: "mcp-schedule-tools",
  threads: true,
  async run({ startPeer, repoRoot }, record) {
    const ids = makeIds();
    let step = 700;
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
            providerInstances: {
              [AGENT.instanceId]: holderProvider(repoRoot, files),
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
          },
        };
      },
    });
    const { client } = server;
    await replayModels(client);
    const hasNode = server.backend !== "without-node";
    const takenOver =
      hasNode &&
      server.backend !== "node" &&
      NodeFS.existsSync(
        NodePath.join(server.home, "userdata", "orchestration-backups", "current.json"),
      );
    const rpc = async (method, payload) =>
      unwrapExit(await client.request(method, payload), method);
    const mask = createPathMask([["TMP", server.tmp]]);
    const misplaced = [];
    let requests = 0;
    /** One `tools/call`, recorded as `as`; `node`: ortresd leaves it to Node. */
    const ask = async (who, name, args, { as, node = false }) => {
      const id = ++requests;
      const answer = await who.session.post(call(id, name, args));
      const reached =
        NodeFS.existsSync(files.inNode) &&
        NodeFS.readFileSync(files.inNode, "utf8").includes(`${who.session.id} ${id} `);
      const goesToNode = takenOver ? node && !wordedHere(answer.body) : hasNode;
      if (reached !== goesToNode) {
        misplaced.push(`${as} (${who.name}): answered by ${reached ? "Node" : "ortresd"}`);
      }
      const body = answer.body.startsWith("{") ? JSON.parse(answer.body) : undefined;
      const result = body?.result ?? body?.error ?? answer.body;
      record(`${as} (${who.name})`, even({ status: answer.status, result }));
      return result.structuredContent;
    };
    let tasks;
    client.stream("scheduledTasks.subscribe", {}, (snapshot) => {
      tasks = snapshot.tasks;
    });
    /** The task as it is saved, once `matches` holds. */
    const stored = async (label, id, matches = () => true) => {
      const task = await until(`${label} to be stored`, () =>
        tasks?.find((candidate) => candidate.id === id && matches(candidate)),
      );
      const { createdAt: _, updatedAt: __, ...rest } = task;
      record(
        `${label}.stored`,
        even({ ...rest, webhook: rest.webhook && { hasSecret: rest.webhook.hasSecret } }),
      );
    };
    const schedule = (who, args, options) => ask(who, "schedule_task", args, options);

    try {
      const workspace = makeGitRepository(NodePath.join(server.tmp, "workspace-schedules"));
      await createProject(client, ids, workspace, "MCP schedules");
      const { projectId } = ids;
      const own = nextId();
      await launchThread(client, {
        commandId: nextId(),
        threadId: own,
        projectId,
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

      const hourly = { type: "interval", everyMs: 3_600_000 };
      const review = { prompt: "Review the pull requests\nand report", schedule: hourly };
      await schedule(readOnly, { ...review, projectId }, { as: "create" });
      const bound = await schedule(agent, review, { as: "create" });
      await stored("create", bound.scheduledTaskId);

      const nightly = {
        prompt: "Look again",
        title: "Nightly",
        enabled: false,
        schedule: JSON.stringify({ type: "fixed_time", timeOfDay: "03:00" }),
        bindToCurrentThread: false,
        clientRequestId: "nightly",
      };
      const first = await schedule(agent, nightly, { as: "create.unbound" });
      await stored("create.unbound", first.scheduledTaskId);
      const again = await schedule(agent, nightly, { as: "create.again" });
      record("create.again.same", again.scheduledTaskId === first.scheduledTaskId);

      const fromOutside = await schedule(
        full,
        { ...review, projectId, freshSession: true },
        { as: "create.fresh" },
      );
      await stored("create.fresh", fromOutside.scheduledTaskId);
      // Without a tunnel the hook has no URL.
      const hook = await schedule(
        agent,
        { prompt: "Triage it", schedule: { type: "webhook", signature: null } },
        { as: "create.webhook" },
      );
      await stored("create.webhook", hook.scheduledTaskId);

      await schedule(agent, { prompt: "No schedule" }, { as: "create.half" });
      await schedule(full, review, { as: "create.noProject" });
      await schedule(full, { ...review, projectId: "nobody" }, { as: "create.unknownProject" });
      await schedule(
        full,
        { ...review, projectId, bindToCurrentThread: true },
        { as: "create.cannotBind" },
      );
      await schedule(
        agent,
        { ...review, schedule: { type: "interval", everyMs: 1000 } },
        { as: "create.tooOften", node: true },
      );
      await schedule(agent, { ...review, extra: 1 }, { as: "create.extra", node: true });

      const scheduledTaskId = bound.scheduledTaskId;
      await schedule(readOnly, { scheduledTaskId, enabled: false }, { as: "update" });
      await schedule(full, { scheduledTaskId, enabled: false }, { as: "update" });
      await stored("update", scheduledTaskId, (task) => !task.enabled);
      await schedule(
        agent,
        { scheduledTaskId, bindToCurrentThread: false, freshSession: true },
        { as: "update.both" },
      );
      await schedule(agent, { scheduledTaskId, freshSession: true }, { as: "update.fresh" });
      await stored("update.fresh", scheduledTaskId, (task) => task.threadMode === "fresh_session");
      await schedule(
        agent,
        { scheduledTaskId, bindToCurrentThread: false, title: "Unbound" },
        { as: "update.unbind" },
      );
      await stored("update.unbind", scheduledTaskId, (task) => task.threadId === null);
      await schedule(
        full,
        { scheduledTaskId, bindToCurrentThread: true },
        { as: "update.cannotBind" },
      );
      await schedule(
        agent,
        { scheduledTaskId: "nobody", enabled: false },
        { as: "update.unknown" },
      );

      const { providers } = await rpc("server.getConfig", {});
      const advertised = () =>
        providers.some(
          ({ instanceId, models }) =>
            instanceId === ANSWERS.instanceId && models.some(({ slug }) => slug === ANSWERS.model),
        );
      record("launch.model.advertised", advertised());
      const launch = (modelSelection, options) =>
        ask(full, "t3_thread_launch", { title: "Named", projectId, modelSelection }, options);
      await launch({ ...ANSWERS, model: "nothing-like-it" }, { as: "launch.unknown", node: true });
      const options = [{ id: "nothing", value: "high" }];
      await launch({ ...ANSWERS, options }, { as: "launch.option" });
      await launch(ANSWERS, { as: "launch" });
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
