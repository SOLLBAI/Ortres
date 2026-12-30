import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import {
  createProject,
  getProjection,
  launchThread,
  makeIds,
  waitForPendingRequest,
  waitForRun,
} from "./flows.mjs";
import { createPathMask, makeGitRepository, replayModels, sleep, unwrapExit } from "./harness.mjs";
import {
  AGENT,
  call,
  door,
  holderProvider,
  mintClient,
  noteNodeCalls,
  request,
} from "./mcp-endpoint-flow.mjs";
import { wordedHere } from "./mcp-protocol-flow.mjs";

const ANSWERS = { instanceId: "devReplay", model: "multi-turn" };
const QUESTION = { instanceId: "devReplay", model: "question" };
const TARGET = { providerInstanceId: "devReplay", model: "multi-turn" };
const ASKING = { providerInstanceId: "devReplay", model: "question" };
const NOBODY = "00000000-0000-4000-8000-000000000000";
const WAIT_MS = 30_000;

/** Counts that depend on how many events were written meanwhile. */
const VOLATILE_NUMBERS =
  /(\\*"(?:sequence|position|nextPosition|earlierPosition|durationMs)\\*":)\d+/gu;
/** Ids made from a random one: a launch's thread and a worktree's folder. */
const HASHES = /(?<![0-9a-f])[0-9a-f]{64}(?![0-9a-f])|(?<=moved-)[0-9a-f]{16}/gu;
/** A percent-encoded `:` ends in `A`, so the runner would not see where the id after it starts. */
const ENCODED_ID = /(%(?:25)*3A)(?=[0-9a-f]{8}-[0-9a-f]{4}-)/gu;

export const even = (value) =>
  JSON.parse(
    JSON.stringify(value)
      .replace(VOLATILE_NUMBERS, (_, key) => `${key}0`)
      .replace(HASHES, "<HASH>")
      .replace(ENCODED_ID, "$1-"),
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
 * The thread, delegation, queue, worktree and project tools of `/mcp`, called as a running agent,
 * as one with narrower modes and as outside clients, with what they wrote read back. ortresd
 * answers most of them itself; a witness in Node says call by call which ones reached Node.
 */
export const mcpThreadToolsFlow = {
  name: "mcp-thread-tools",
  threads: true,
  async run({ startPeer, repoRoot }, record) {
    const ids = makeIds();
    let step = 300;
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
    const taken = NodeFS.existsSync(
      NodePath.join(server.home, "userdata", "orchestration-backups", "current.json"),
    );
    const rpc = async (method, payload) =>
      unwrapExit(await client.request(method, payload), method);
    const mask = createPathMask([["TMP", server.tmp]]);
    /** The calls that did not go where they should. */
    const misplaced = [];
    // Node answers everything when it is the server, and when ortresd did not take the threads over.
    const hasNode = server.backend !== "without-node";
    const takenOver = hasNode && server.backend !== "node" && taken;
    let requests = 0;

    /**
     * One `tools/call`. `node`: ortresd leaves it to Node, or `"either"`. `eitherTransfer`: the
     * record leaves out `resultContextTransferId`, which the answer may or may not have yet.
     */
    const ask = async (who, name, args, options = {}) => {
      const { node = false, as, eitherTransfer = false, eitherStart = false } = options;
      const id = ++requests;
      const answer = await who.session.post(call(id, name, args));
      const reached =
        NodeFS.existsSync(files.inNode) &&
        NodeFS.readFileSync(files.inNode, "utf8").includes(`${who.session.id} ${id} `);
      const goesToNode = takenOver ? node && !wordedHere(answer.body) : hasNode;
      if (node !== "either" && reached !== goesToNode) {
        misplaced.push(`${as ?? name} (${who.name}): answered by ${reached ? "Node" : "ortresd"}`);
      }
      const body = answer.body.startsWith("{") ? JSON.parse(answer.body) : undefined;
      const result = body?.result ?? body?.error ?? answer.body;
      if (as !== undefined) {
        let recorded = JSON.stringify({ status: answer.status, result });
        if (eitherTransfer) {
          // In the structured content and, escaped, in the text.
          recorded = recorded.replace(
            /(\\?"resultContextTransferId\\?":)\\?"context-transfer:[^"\\]*\\?"/gu,
            "$1null",
          );
        }
        if (eitherStart) {
          // Node reads the run back from ortresd, where it may have gone one step on.
          recorded = recorded.replace(
            /(\\?"status\\?":\\?")(?:preparing|starting)(\\?")/gu,
            "$1preparing$2",
          );
        }
        record(`${as} (${who.name})`, even(JSON.parse(recorded)));
      }
      return result.structuredContent;
    };
    /**
     * Waits until the caller's task has its result, which is written together with its transfer. A
     * run ends a few milliseconds earlier, so a read in between has the status and no transfer.
     */
    const resultWritten = (threadId, taskId) =>
      until(`the result of ${taskId}`, async () =>
        (await getProjection(client, threadId)).subagents.some(
          (task) => task.id === taskId && task.result !== null,
        ),
      );
    const stored = async (threadId) => {
      const { thread } = await getProjection(client, threadId);
      const { updatedAt: _, ...rest } = thread;
      return even(rest);
    };
    const runs = async (threadId) =>
      (await getProjection(client, threadId)).runs.map(({ ordinal, status }) => ({
        ordinal,
        status,
      }));
    /** The agent that has started since the last one was read. */
    const arrived = async (name, inside) => {
      await until(`the ${name} agent`, () => NodeFS.existsSync(files.door));
      const { url, authorization } = JSON.parse(NodeFS.readFileSync(files.door, "utf8"));
      NodeFS.rmSync(files.door);
      return { name, session: await door({ url, mask }, authorization).open(inside) };
    };
    const thread = async (title, modelSelection, text) => {
      const threadId = nextId();
      await launchThread(client, {
        commandId: nextId(),
        threadId,
        projectId: ids.projectId,
        title,
        modelSelection,
        ...(text === undefined
          ? {}
          : { initialMessage: { messageId: nextId(), text, attachments: [] } }),
      });
      return threadId;
    };

    try {
      const workspace = makeGitRepository(NodePath.join(server.tmp, "workspace-tools"));
      await createProject(client, ids, workspace, "MCP tools");
      const own = await thread("Caller", AGENT, "Hold the turn");
      const agent = await arrived("agent");
      const outside = async (name, access) => ({
        name,
        session: await door(
          { url: new URL("/mcp", server.origin).href, mask },
          await mintClient(repoRoot, server, access),
        ).open(),
      });
      const full = await outside("full", "full-access");
      const readOnly = await outside("read-only", "read-only");
      const clients = [full, readOnly];

      // orchestrator_capabilities
      // What a folder that nobody scanned adds only Node can list, so ortresd hands these over
      // while the caller's folder has no snapshot. The outside clients below have no folder.
      await ask(agent, "orchestrator_capabilities", {}, { node: "either", as: "capabilities" });
      await ask(
        agent,
        "orchestrator_capabilities",
        { search: "multi" },
        { node: "either", as: "capabilities.search" },
      );
      for (const who of clients) {
        await ask(who, "orchestrator_capabilities", {}, { as: "capabilities" });
      }
      await ask(
        agent,
        "orchestrator_capabilities",
        { extra: 1 },
        { node: true, as: "capabilities.extra" },
      );

      // create_threads
      const created = await ask(
        agent,
        "create_threads",
        {
          threads: [
            { title: "Worker one", prompt: "First of the workers", target: TARGET },
            { title: "Worker two", target: TARGET },
          ],
          clientRequestId: "workers",
        },
        { as: "create_threads" },
      );
      const [worker, idle] = created.threads.map(({ threadId }) => threadId);
      await waitForRun(client, worker, 1);
      record("create_threads.stored", [await stored(worker), await stored(idle)]);
      for (const who of clients) {
        await ask(
          who,
          "create_threads",
          { threads: [{ title: "Not mine" }] },
          { node: true, as: "create_threads" },
        );
      }
      await ask(
        agent,
        "create_threads",
        { threads: [{ title: "Unknown", target: { providerInstanceId: "nobody" } }] },
        // ortresd cannot scan a folder, so a refusal that a scan could overturn is Node's.
        { node: true, as: "create_threads.unknownProvider" },
      );
      await ask(
        agent,
        "create_threads",
        { threads: [], extra: 1 },
        { node: true, as: "create_threads.extra" },
      );

      // t3_thread_list, _read, _wait
      for (const who of [agent, full, readOnly]) {
        const projectId = ids.projectId;
        await ask(who, "t3_thread_list", { projectId }, { as: "list" });
        await ask(who, "t3_thread_read", { threadId: worker }, { as: "read" });
        await ask(who, "t3_thread_wait", { threadId: worker, timeoutMs: 1000 }, { as: "wait" });
      }
      await ask(
        agent,
        "t3_thread_list",
        { titleContains: "Worker", limit: 1 },
        { as: "list.page" },
      );
      await ask(agent, "t3_thread_list", { projectId: NOBODY }, { as: "list.unknownProject" });
      await ask(agent, "t3_thread_list", { limit: 0 }, { node: true, as: "list.badLimit" });
      await ask(
        agent,
        "t3_thread_list",
        { environmentId: NOBODY },
        { node: true, as: "list.elsewhere" },
      );
      await ask(agent, "t3_thread_list", { extra: 1 }, { node: true, as: "list.extra" });
      await ask(agent, "t3_thread_read", { threadId: "nobody" }, { as: "read.unknown" });
      await ask(
        agent,
        "t3_thread_read",
        { threadId: worker, extra: 1 },
        { node: true, as: "read.extra" },
      );
      await ask(
        agent,
        "t3_thread_wait",
        { threadId: "nobody", timeoutMs: 1000 },
        { as: "wait.unknown" },
      );
      await ask(
        agent,
        "t3_thread_wait",
        { threadId: worker, extra: 1 },
        { node: true, as: "wait.extra" },
      );

      // t3_thread_send
      await ask(
        agent,
        "t3_thread_send",
        { threadId: worker, message: "Second of the workers", clientRequestId: "again" },
        { as: "send" },
      );
      await waitForRun(client, worker, 2);
      await ask(agent, "t3_thread_read", { threadId: worker, limit: 4 }, { as: "send.read" });
      await ask(
        full,
        "t3_thread_send",
        { threadId: idle, message: "From outside" },
        { as: "send" },
      );
      await waitForRun(client, idle, 1);
      await ask(full, "t3_thread_read", { threadId: idle }, { as: "send.read" });
      await ask(readOnly, "t3_thread_send", { threadId: idle, message: "No" }, { as: "send" });
      await ask(
        agent,
        "t3_thread_send",
        { threadId: "nobody", message: "No" },
        { as: "send.unknown" },
      );
      await ask(
        agent,
        "t3_thread_send",
        { threadId: "nobody", message: "No", extra: 1 },
        { node: true, as: "send.extra" },
      );

      // t3_pending_request
      const asking = await thread("Asking", QUESTION, "Ask me");
      const pending = await waitForPendingRequest(client, asking);
      for (const who of [agent, full, readOnly]) {
        await ask(
          who,
          "t3_pending_request",
          { action: "list", threadId: asking },
          { as: "request.list" },
        );
        await ask(
          who,
          "t3_pending_request",
          { action: "read", threadId: asking, requestId: pending.id },
          { as: "request.read" },
        );
        await ask(
          who,
          "t3_thread_wait",
          { threadId: asking, timeoutMs: 1000 },
          { as: "wait.question" },
        );
      }
      const { turnItems } = await getProjection(client, asking);
      const [first] = turnItems.find(({ type }) => type === "user_input_request").questions;
      const answer = {
        action: "respond",
        threadId: asking,
        requestId: pending.id,
        answers: { [first.id]: first.options[0]?.value ?? first.options[0]?.label ?? "Yes" },
      };
      await ask(readOnly, "t3_pending_request", answer, { as: "request.respond" });
      await ask(
        agent,
        "t3_pending_request",
        { action: "read", threadId: asking, requestId: "nobody" },
        { as: "request.unknown" },
      );
      await ask(
        agent,
        "t3_pending_request",
        { action: "respond", threadId: asking },
        { as: "request.noRequestId" },
      );
      await ask(agent, "t3_pending_request", answer, { as: "request.respond" });
      await waitForRun(client, asking, 1);
      await ask(
        agent,
        "t3_pending_request",
        { action: "list", threadId: asking },
        { as: "request.respond.list" },
      );
      await ask(full, "t3_pending_request", answer, { as: "request.respond.again" });
      await ask(
        agent,
        "t3_pending_request",
        { ...answer, extra: 1 },
        { node: true, as: "request.extra" },
      );

      // t3_queue
      const busy = await thread("Busy", QUESTION, "Stay busy");
      await waitForPendingRequest(client, busy);
      for (const [who, message] of [
        [agent, "One"],
        [agent, "Two"],
        [full, "Three"],
      ]) {
        await ask(
          who,
          "t3_thread_send",
          { threadId: busy, message, mode: "queue" },
          { as: `queue.add.${message}` },
        );
      }
      const queue = async (who, args, as, options) =>
        ask(who, "t3_queue", { threadId: busy, ...args }, { as, ...options });
      let listed;
      for (const who of [agent, full, readOnly]) {
        listed = await queue(who, { action: "list" }, "queue.list");
      }
      const [one, two, three] = listed.items.map(({ queuedRunId }) => queuedRunId);
      await queue(agent, { action: "list", cursor: 1, limit: 1 }, "queue.page");
      await queue(agent, { action: "read", queuedRunId: two }, "queue.read");
      await queue(readOnly, { action: "cancel", queuedRunId: two }, "queue.cancel");
      await queue(agent, { action: "edit", queuedRunId: two, text: "Two, edited" }, "queue.edit");
      await queue(
        agent,
        { action: "reorder", queuedRunId: three, beforeRunId: one },
        "queue.reorder",
      );
      await queue(full, { action: "cancel", queuedRunId: one }, "queue.cancel");
      await queue(agent, { action: "list" }, "queue.after");
      await queue(agent, { action: "read", queuedRunId: "nobody" }, "queue.unknown");
      await queue(agent, { action: "edit", queuedRunId: two }, "queue.noText");
      await queue(agent, { action: "list", extra: 1 }, "queue.extra", { node: true });
      const active = (await getProjection(client, busy)).runs.find(({ ordinal }) => ordinal === 1);
      await queue(
        agent,
        { action: "promote_to_steer", queuedRunId: two, targetRunId: "nobody" },
        "queue.promote.unknown",
      );
      await queue(
        agent,
        { action: "promote_to_steer", queuedRunId: two, targetRunId: active.id },
        "queue.promote",
      );
      await queue(agent, { action: "list" }, "queue.promoted");

      // t3_thread_interrupt
      const stuck = await thread("Stuck", QUESTION, "Never answered");
      await waitForPendingRequest(client, stuck);
      await ask(readOnly, "t3_thread_interrupt", { threadId: stuck }, { as: "interrupt" });
      await ask(agent, "t3_thread_interrupt", { threadId: "nobody" }, { as: "interrupt.unknown" });
      await ask(
        agent,
        "t3_thread_interrupt",
        { threadId: "nobody", extra: 1 },
        { node: true, as: "interrupt.extra" },
      );
      await ask(agent, "t3_thread_interrupt", { threadId: stuck }, { as: "interrupt" });
      await waitForRun(client, stuck, 1);
      record("interrupt.runs", await runs(stuck));
      await ask(full, "t3_thread_interrupt", { threadId: stuck }, { as: "interrupt.idle" });

      // delegate_task, task_status, task_cancel
      const done = await ask(
        agent,
        "delegate_task",
        {
          task: "Answer at once",
          target: TARGET,
          title: "Quick child",
          mode: "wait",
          timeoutMs: 30_000,
          clientRequestId: "quick",
        },
        // The wait ends with the run, which the result and its transfer may or may not follow.
        { as: "delegate.wait", eitherTransfer: true },
      );
      await resultWritten(own, done.taskId);
      await ask(agent, "task_status", { taskId: done.taskId }, { as: "task_status.done" });
      const slow = await ask(
        agent,
        "delegate_task",
        { task: "Ask first", target: ASKING, title: "Slow child" },
        { as: "delegate.async" },
      );
      await waitForPendingRequest(client, slow.childThreadId);
      await ask(agent, "task_status", { taskId: slow.taskId }, { as: "task_status.waiting" });
      await ask(
        agent,
        "task_cancel",
        { taskId: slow.taskId, reason: "Enough" },
        { as: "task_cancel" },
      );
      await waitForRun(client, slow.childThreadId, 1);
      await resultWritten(own, slow.taskId);
      await ask(agent, "task_status", { taskId: slow.taskId }, { as: "task_status.cancelled" });
      await ask(agent, "task_cancel", { taskId: done.taskId }, { as: "task_cancel.done" });
      for (const who of clients) {
        await ask(who, "delegate_task", { task: "Not mine" }, { node: true, as: "delegate" });
        await ask(who, "task_status", { taskId: done.taskId }, { node: true, as: "task_status" });
        await ask(who, "task_cancel", { taskId: done.taskId }, { node: true, as: "task_cancel" });
      }
      await ask(agent, "task_status", { taskId: "nobody" }, { as: "task_status.unknown" });
      await ask(agent, "task_cancel", { taskId: "nobody" }, { as: "task_cancel.unknown" });
      await ask(
        agent,
        "delegate_task",
        { task: "No", target: { providerInstanceId: "nobody" } },
        { node: true, as: "delegate.unknownProvider" },
      );
      await ask(
        agent,
        "delegate_task",
        { task: "No", extra: 1, target: { providerInstanceId: "nobody" } },
        { node: true, as: "delegate.extra" },
      );
      await ask(
        agent,
        "task_status",
        { taskId: "nobody", extra: 1 },
        { node: true, as: "task_status.extra" },
      );
      await ask(
        agent,
        "task_cancel",
        { taskId: "nobody", extra: 1 },
        { node: true, as: "task_cancel.extra" },
      );

      // t3_thread_organize
      const organize = async (who, args, as, options) => {
        await ask(who, "t3_thread_organize", { threadId: worker, ...args }, { as, ...options });
        record(`${as}.stored (${who.name})`, await stored(worker));
      };
      await organize(agent, { action: "pin" }, "organize.pin");
      await organize(agent, { action: "unpin" }, "organize.unpin");
      await organize(
        full,
        { action: "snooze", snoozedUntil: "2199-01-01T00:00:00.000Z" },
        "organize.snooze",
      );
      await ask(agent, "t3_thread_list", { snoozed: true }, { as: "list.snoozed" });
      await organize(full, { action: "unsnooze" }, "organize.unsnooze");
      await organize(agent, { action: "mark_unread" }, "organize.mark_unread");
      await organize(agent, { action: "settle" }, "organize.settle");
      await organize(agent, { action: "unsettle" }, "organize.unsettle");
      await organize(agent, { action: "archive" }, "organize.archive");
      await organize(agent, { action: "unarchive" }, "organize.unarchive");
      await organize(readOnly, { action: "pin" }, "organize.pin");
      await organize(agent, { action: "snooze" }, "organize.snooze.noTime");
      await ask(
        agent,
        "t3_thread_organize",
        { threadId: "nobody", action: "pin" },
        { as: "organize.unknown" },
      );
      await ask(
        agent,
        "t3_thread_organize",
        { threadId: "nobody", action: "pin", extra: 1 },
        { node: true, as: "organize.extra" },
      );

      // t3_thread_configure
      for (const who of [agent, full, readOnly]) {
        await ask(who, "t3_thread_configure", { threadId: idle }, { as: "configure.read" });
      }
      const selection = { instanceId: "devReplay", model: "question" };
      await ask(
        readOnly,
        "t3_thread_configure",
        { threadId: idle, modelSelection: selection },
        { as: "configure.set" },
      );
      await ask(
        agent,
        "t3_thread_configure",
        { threadId: idle, modelSelection: selection },
        { as: "configure.set" },
      );
      await ask(agent, "t3_thread_configure", { threadId: idle }, { as: "configure.set.read" });
      await ask(agent, "t3_thread_configure", { threadId: "nobody" }, { as: "configure.unknown" });
      await ask(
        agent,
        "t3_thread_configure",
        { threadId: idle, extra: 1 },
        { node: true, as: "configure.extra" },
      );

      // t3_thread_transfer
      await ask(
        agent,
        "t3_thread_transfer",
        { action: "status", threadId: worker },
        { as: "transfer.status.none" },
      );
      const fork = await ask(
        agent,
        "t3_thread_transfer",
        { action: "fork", threadId: worker, title: "Forked" },
        { as: "transfer.fork" },
      );
      for (const who of [agent, full, readOnly]) {
        await ask(
          who,
          "t3_thread_transfer",
          { action: "status", threadId: fork.targetThreadId },
          { as: "transfer.status" },
        );
      }
      await ask(
        readOnly,
        "t3_thread_transfer",
        { action: "fork", threadId: worker },
        { as: "transfer.fork" },
      );
      await ask(
        agent,
        "t3_thread_transfer",
        { action: "merge_back", threadId: worker },
        { as: "transfer.noTarget" },
      );
      await ask(
        agent,
        "t3_thread_transfer",
        { action: "status", threadId: "nobody" },
        { as: "transfer.unknown" },
      );
      await ask(
        agent,
        "t3_thread_transfer",
        { action: "status", threadId: worker, extra: 1 },
        { node: true, as: "transfer.extra" },
      );

      // t3_thread_search
      for (const who of [agent, full, readOnly]) {
        await ask(
          who,
          "t3_thread_search",
          { query: "Worker", projectId: ids.projectId },
          { as: "search.title" },
        );
      }
      await ask(
        agent,
        "t3_thread_search",
        { query: "of the workers", limit: 1 },
        { as: "search.text" },
      );
      await ask(agent, "t3_thread_search", { query: "zzzzzz" }, { as: "search.none" });
      await ask(agent, "t3_thread_search", { query: "x" }, { node: true, as: "search.short" });
      await ask(
        agent,
        "t3_thread_search",
        { query: "Worker", extra: 1 },
        { node: true, as: "search.extra" },
      );

      // run_scheduled_task_now
      const taskId = "scheduled-task:tools";
      await rpc("scheduledTasks.upsert", {
        id: taskId,
        title: "Tools",
        prompt: "Prompt of the task",
        enabled: false,
        schedule: { type: "interval", everyMs: 3_600_000 },
        projectId: ids.projectId,
        workspaceStrategy: { type: "root" },
        modelSelection: ANSWERS,
        runtimeMode: "full-access",
        interactionMode: "default",
      });
      await ask(readOnly, "run_scheduled_task_now", { taskId }, { as: "scheduled.run" });
      for (const who of [agent, full]) {
        const ran = await ask(who, "run_scheduled_task_now", { taskId }, { as: "scheduled.run" });
        await waitForRun(client, ran.threadId, 1);
        record(`scheduled.thread (${who.name})`, await runs(ran.threadId));
      }
      await ask(
        agent,
        "run_scheduled_task_now",
        { taskId: "scheduled-task:none" },
        { as: "scheduled.unknown" },
      );
      await ask(
        agent,
        "run_scheduled_task_now",
        { taskId: "scheduled-task:none", extra: 1 },
        { node: true, as: "scheduled.extra" },
      );

      // t3_agent_profiles, t3_project_*
      const source = makeGitRepository(NodePath.join(server.tmp, "clone-source"));
      for (const who of [agent, full, readOnly]) {
        await ask(who, "t3_agent_profiles", {}, { as: "profiles" });
        await ask(who, "t3_project_list", {}, { as: "project.list" });
        await ask(who, "t3_project_read", { projectId: ids.projectId }, { as: "project.read" });
      }
      await ask(agent, "t3_agent_profiles", { includeArchived: true }, { as: "profiles.archived" });
      await ask(agent, "t3_agent_profiles", { extra: 1 }, { node: true, as: "profiles.extra" });
      await ask(
        agent,
        "t3_project_list",
        { limit: 0 },
        { node: true, as: "project.list.badLimit" },
      );
      await ask(agent, "t3_project_list", { extra: 1 }, { node: true, as: "project.list.extra" });
      await ask(agent, "t3_project_read", { projectId: NOBODY }, { as: "project.read.unknown" });
      await ask(
        agent,
        "t3_project_read",
        { projectId: ids.projectId, extra: 1 },
        { node: true, as: "project.read.extra" },
      );
      const destination = NodePath.join(server.tmp, "cloned");
      const clone = { remoteUrl: source, destinationPath: destination };
      await ask(readOnly, "t3_project_clone", clone, { as: "project.clone" });
      await ask(agent, "t3_project_clone", clone, { as: "project.clone" });
      record("project.clone.files", NodeFS.readdirSync(destination).sort());
      await ask(full, "t3_project_clone", clone, { as: "project.clone.notEmpty" });
      await ask(
        agent,
        "t3_project_clone",
        { ...clone, extra: 1 },
        { node: true, as: "project.clone.extra" },
      );
      const register = { title: "Cloned", workspaceRoot: destination };
      await ask(readOnly, "t3_project_create", register, { as: "project.create" });
      const project = await ask(agent, "t3_project_create", register, { as: "project.create" });
      const projectId = project.id;
      await ask(full, "t3_project_create", register, { as: "project.create.again" });
      await ask(
        agent,
        "t3_project_create",
        { ...register, extra: 1 },
        { node: true, as: "project.create.extra" },
      );
      await ask(
        readOnly,
        "t3_project_update",
        { projectId, title: "No" },
        { as: "project.update" },
      );
      await ask(
        agent,
        "t3_project_update",
        { projectId, title: "Renamed", pinned: true },
        { as: "project.update" },
      );
      await ask(agent, "t3_project_read", { projectId }, { as: "project.update.read" });
      await ask(
        agent,
        "t3_project_update",
        { projectId: NOBODY, title: "No" },
        { as: "project.update.unknown" },
      );
      await ask(
        agent,
        "t3_project_update",
        { projectId: NOBODY, title: "No", extra: 1 },
        { node: true, as: "project.update.extra" },
      );

      // t3_thread_launch
      const launch = {
        title: "Launched",
        projectId,
        modelSelection: ANSWERS,
        message: "Go",
        clientRequestId: "launch",
      };
      await ask(readOnly, "t3_thread_launch", launch, { as: "launch" });
      const launched = await ask(agent, "t3_thread_launch", launch, {
        eitherStart: true,
        as: "launch",
      });
      await waitForRun(client, launched.threadId, 1);
      record("launch.stored", await stored(launched.threadId));
      const idleLaunch = await ask(
        full,
        "t3_thread_launch",
        { title: "Idle", projectId },
        { as: "launch.idle" },
      );
      record("launch.idle.stored", await stored(idleLaunch.threadId));
      await ask(
        agent,
        "t3_thread_launch",
        { title: "No", projectId: NOBODY },
        { as: "launch.unknownProject" },
      );
      await ask(
        agent,
        "t3_thread_launch",
        { title: "No", projectId: NOBODY, extra: 1 },
        { node: true, as: "launch.extra" },
      );

      await ask(agent, "t3_project_delete", { projectId }, { as: "project.delete.notEmpty" });
      await ask(
        readOnly,
        "t3_project_delete",
        { projectId, force: true },
        { as: "project.delete" },
      );
      await ask(
        agent,
        "t3_project_delete",
        { projectId: NOBODY, extra: 1 },
        { node: true, as: "project.delete.extra" },
      );
      await ask(full, "t3_project_delete", { projectId, force: true }, { as: "project.delete" });
      await ask(agent, "t3_project_read", { projectId }, { as: "project.delete.read" });
      record("project.delete.folder", NodeFS.existsSync(destination));

      // A second agent, narrower than the first, whose turn asks for a result.
      await ask(
        agent,
        "t3_thread_launch",
        {
          title: "Narrow",
          modelSelection: AGENT,
          runtimeMode: "approval-required",
          message: "Answer with data",
          outputSchema: {
            type: "object",
            properties: { done: { type: "boolean" } },
            required: ["done"],
          },
        },
        { node: "either", eitherStart: true, as: "launch.narrow" },
      );
      const narrow = await arrived("narrow");
      await ask(
        narrow,
        "t3_thread_send",
        { threadId: own, message: "No" },
        { as: "send.aboveMode" },
      );
      await ask(narrow, "t3_thread_interrupt", { threadId: own }, { as: "interrupt.aboveMode" });
      await ask(
        narrow,
        "t3_thread_organize",
        { threadId: own, action: "pin" },
        { as: "organize.aboveMode" },
      );
      await ask(
        narrow,
        "create_threads",
        { threads: [{ title: "Wide", runtimeMode: "full-access" }] },
        { as: "create_threads.aboveMode" },
      );
      await ask(
        narrow,
        "delegate_task",
        { task: "No", runtimeMode: "full-access" },
        { as: "delegate.aboveMode" },
      );
      await ask(
        narrow,
        "t3_thread_launch",
        { title: "No", runtimeMode: "full-access" },
        { as: "launch.aboveMode" },
      );
      await ask(narrow, "run_scheduled_task_now", { taskId }, { as: "scheduled.aboveMode" });
      await ask(narrow, "t3_submit_output", { json: '{"done":"no"}' }, { as: "submit.mismatch" });
      await ask(narrow, "t3_submit_output", { json: "{" }, { as: "submit.notJson" });
      await ask(narrow, "t3_submit_output", { json: '{"done":true}' }, { as: "submit" });
      await ask(
        narrow,
        "t3_submit_output",
        { json: '{"done":true}', extra: 1 },
        { node: true, as: "submit.extra" },
      );
      await ask(agent, "t3_submit_output", { json: "{}" }, { as: "submit.notAsked" });
      for (const who of clients) {
        await ask(who, "t3_submit_output", { json: "{}" }, { node: true, as: "submit" });
      }

      // t3_worktree_*
      for (const who of clients) {
        await ask(who, "t3_worktree_list", { threadId: worker }, { as: "worktree.list" });
        await ask(who, "t3_worktree_status", {}, { node: true, as: "worktree.status" });
        await ask(
          who,
          "t3_worktree_handoff",
          { branch: "not-mine" },
          { node: true, as: "worktree.handoff" },
        );
      }
      await ask(narrow, "t3_worktree_status", {}, { as: "worktree.status" });
      await ask(
        narrow,
        "t3_worktree_status",
        { extra: 1 },
        { node: true, as: "worktree.status.extra" },
      );
      await ask(narrow, "t3_worktree_list", {}, { as: "worktree.list" });
      await ask(
        narrow,
        "t3_worktree_list",
        { threadId: "nobody" },
        { as: "worktree.list.unknown" },
      );
      await ask(
        narrow,
        "t3_worktree_list",
        { limit: -1 },
        { node: true, as: "worktree.list.badLimit" },
      );
      await ask(
        narrow,
        "t3_worktree_list",
        { extra: 1 },
        { node: true, as: "worktree.list.extra" },
      );
      await ask(
        narrow,
        "t3_worktree_handoff",
        { branch: "x", baseRef: "no-such-ref" },
        { as: "worktree.handoff.badBase" },
      );
      await ask(
        narrow,
        "t3_worktree_handoff",
        { branch: "x", extra: 1 },
        { node: true, as: "worktree.handoff.extra" },
      );
      await ask(
        narrow,
        "t3_worktree_handoff",
        { branch: "moved", runSetupScript: false },
        { as: "worktree.handoff" },
      );
      await ask(
        full,
        "t3_worktree_list",
        { threadId: worker, query: "moved" },
        { as: "worktree.handoff.list" },
      );
      NodeFS.writeFileSync(files.release, "");
      record("request.ping", (await agent.session.post(request(++requests, "ping"))).status);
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
