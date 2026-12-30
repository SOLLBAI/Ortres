/** Tools of `/mcp` that name another machine: a linked environment runs them. */
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import { createProject, getProjection, launchThread, makeIds } from "./flows.mjs";
import { createPathMask, makeGitRepository, sleep, unwrapExit } from "./harness.mjs";
import { AGENT, call, door, holderProvider, mintClient } from "./mcp-endpoint-flow.mjs";
import { even } from "./mcp-thread-tools-flow.mjs";
import { isQuiet } from "./thread-tables.mjs";

const WAIT_MS = 60_000;

async function until(what, read) {
  const deadline = Date.now() + WAIT_MS;
  for (;;) {
    const found = await read();
    if (found) return found;
    if (Date.now() > deadline) throw new Error(`Timed out waiting for ${what}`);
    await sleep(50);
  }
}

/** `pair` makes a pairing code on a server, and `enable` turns its linked environments on or off. */
export async function linkedTools({ startPeer, repoRoot, pair, enable }, record) {
  const ids = makeIds();
  let step = 700;
  const nextId = () =>
    ids.projectId.replace(/[0-9a-f]{12}$/, (step++).toString(16).padStart(12, "0"));
  let files;
  const here = await startPeer({
    prepare(folder) {
      files = {
        door: NodePath.join(folder, "door.json"),
        release: NodePath.join(folder, "release"),
      };
      return {
        settings: {
          projectSettingsFolded: true,
          defaultModelSelection: AGENT,
          providerInstances: { [AGENT.instanceId]: holderProvider(repoRoot, files) },
        },
      };
    },
  });
  let there;
  try {
    there = await startPeer();
    const project = async (server, projectId, title) => {
      const workspace = makeGitRepository(NodePath.join(server.tmp, "workspace-linked"));
      await createProject(server.client, { ...ids, projectId }, workspace, title);
      return projectId;
    };
    const ownProject = await project(here, ids.projectId, "Here");
    const farProject = await project(there, nextId(), "There");
    await enable(here.client, true);
    await enable(there.client, true);
    const link = unwrapExit(
      await here.client.request("peerLinks.link", {
        url: there.origin,
        pairingCode: pair(there),
        access: "full-access",
      }),
      "peerLinks.link",
    );
    const { environmentId } = link;

    const threadId = nextId();
    await launchThread(here.client, {
      commandId: nextId(),
      threadId,
      projectId: ownProject,
      title: "Caller",
      modelSelection: AGENT,
      initialMessage: { messageId: nextId(), text: "Hold the turn", attachments: [] },
    });
    await until("the agent", () => NodeFS.existsSync(files.door));
    const inside = JSON.parse(NodeFS.readFileSync(files.door, "utf8"));
    const paths = createPathMask([
      ["HERE", here.tmp],
      ["THERE", there.tmp],
    ]);
    const mask = (text) =>
      paths(text).replaceAll(environmentId, "<PEER_ENV>").replaceAll(link.label, "<LABEL>");
    const agent = await door({ url: inside.url, mask }, inside.authorization).open();
    const outside = { url: new URL("/mcp", here.origin).href, mask };
    const mint = await mintClient(repoRoot, here, "read-only");
    const reader = await door(outside, mint).open();

    let requests = 0;
    const ask = async (as, name, args, session = agent) => {
      const { status, body } = await session.post(call(++requests, name, args));
      const { result, error } = JSON.parse(body);
      // How far a task there is when it is read is up to the two machines.
      const answer = JSON.stringify({ status, result: result ?? error }).replace(
        /(\\?"status\\?":\\?")(?:starting|running)(\\?")/gu,
        "$1running$2",
      );
      const parsed = JSON.parse(answer);
      if (as === "threadsThere") {
        const threads = parsed.result?.structuredContent?.threads;
        if (Array.isArray(threads)) {
          threads.sort((left, right) => left.title.localeCompare(right.title));
          const text = parsed.result?.content?.[0];
          if (text?.type === "text") text.text = JSON.stringify(parsed.result.structuredContent);
        }
      }
      record(`linkedTools.${as}`, even(parsed));
      return result?.structuredContent;
    };
    const target = (model) => ({
      environmentId,
      projectId: farProject,
      providerInstanceId: "devReplay",
      model,
    });
    const task = async (taskId) =>
      (await getProjection(here.client, threadId)).subagents.find(({ id }) => id === taskId);
    /** What the linked environment has of a task's thread. */
    const child = async (taskId) => {
      const { remoteChild } = await task(taskId);
      return await getProjection(there.client, remoteChild.threadId);
    };
    const isOver = (projection) =>
      projection.runs.length > 0 &&
      projection.runs.every(({ status }) => /^(?:completed|cancelled|interrupted)$/u.test(status));

    await ask("read", "t3_project_list", { environmentId });
    await ask("read.badLimit", "t3_project_list", { environmentId, limit: 0 });
    await ask("read.extra", "t3_project_list", { environmentId, extra: 1 });

    const open = await ask("delegate", "delegate_task", {
      task: "Ask first",
      title: "Asks there",
      target: target("question"),
    });
    await ask("status", "task_status", { taskId: open.taskId });
    // Before that, how much the thread there has is up to the two machines.
    await until("the question there", async () =>
      (await child(open.taskId)).runtimeRequests.some(({ status }) => status === "pending"),
    );
    await ask("cancel", "task_cancel", { taskId: open.taskId, reason: "Not needed" });
    await until("the stop there", async () => isOver(await child(open.taskId)));
    await ask("status.cancelled", "task_status", { taskId: open.taskId });
    const stopped = await child(open.taskId);
    record("linkedTools.stoppedThere", {
      title: stopped.thread.title,
      runs: stopped.runs.map(({ ordinal, status }) => ({ ordinal, status })),
      messages: stopped.messages
        .filter(({ role }) => role === "user")
        .map(({ text }) => mask(text)),
    });

    const done = await ask("delegate.wait", "delegate_task", {
      task: "Answer",
      target: target("multi-turn"),
      mode: "wait",
      timeoutMs: 45_000,
    });
    await ask("status.done", "task_status", { taskId: done.taskId });

    await ask("refused.worktree", "delegate_task", {
      task: "Elsewhere",
      target: target("multi-turn"),
      isolation: "worktree",
    });
    const launch = { environmentId, projectId: farProject, title: "Not mine" };
    await ask("refused.reader", "t3_thread_launch", launch, reader);
    await ask("refused.unlinked", "t3_thread_list", { environmentId: nextId() });
    const farThreadIds = await Promise.all(
      [open.taskId, done.taskId].map(async (taskId) => (await task(taskId)).remoteChild.threadId),
    );
    await until("the threads there to settle", () => isQuiet(there.home, farThreadIds));
    const threads = async () =>
      (await ask("threadsThere", "t3_thread_list", { environmentId, projectId: farProject }))
        .threads.length;
    if ((await threads()) !== 2) throw new Error("A refused call started a thread there");
    await enable(here.client, false);
    await ask("refused.off", "t3_thread_list", { environmentId });
  } finally {
    NodeFS.writeFileSync(files.release, "");
    await there?.stop();
    await here.stop();
  }
}
