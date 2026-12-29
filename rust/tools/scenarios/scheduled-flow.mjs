/**
 * Scheduled tasks: one that falls due while the server is down runs once at each next start,
 * whichever process holds the schedule then, and a webhook, a thread and the user reach the same
 * tasks.
 */
import * as NodePath from "node:path";
import * as NodeSqlite from "node:sqlite";

import { createProject, getProjection, makeIds, waitForRun } from "./flows.mjs";
import { makeGitRepository, sleep, unwrapExit } from "./harness.mjs";
import { storedThreads } from "./thread-tables.mjs";
import { ANSWERS, expect, expectEqual } from "./thread-flows.mjs";

/** The schedule is read every five seconds. */
const WAIT_MS = 60_000;

const summary = (task) => ({
  id: task.id,
  enabled: task.enabled,
  schedule: task.schedule,
  threadMode: task.threadMode,
  lastRunStatus: task.lastRunStatus,
  lastRunError: task.lastRunError,
  runCount: task.runCount,
});

function makeDue(home, taskId) {
  const database = new NodeSqlite.DatabaseSync(NodePath.join(home, "userdata", "statev2.sqlite"));
  try {
    const { changes } = database
      .prepare("UPDATE scheduled_tasks SET next_run_at = ? WHERE task_id = ?")
      .run("2020-01-01T00:00:00.000Z", taskId);
    expectEqual(Number(changes), 1, "The tasks that are due");
  } finally {
    database.close();
  }
}

class Tasks {
  constructor(server) {
    this.server = server;
    server.client.stream("scheduledTasks.subscribe", {}, ({ tasks }) => {
      this.all = tasks;
    });
  }

  async request(method, payload) {
    return unwrapExit(await this.server.client.request(method, payload), method);
  }

  async until(what, find) {
    const deadline = Date.now() + WAIT_MS;
    for (;;) {
      const found = this.all && find(this.all);
      if (found) return found;
      expect(Date.now() < deadline, `Timed out waiting for ${what}`, this.all);
      await sleep(100);
    }
  }

  ran(id, times) {
    return this.until(`run ${times} of ${id}`, (tasks) =>
      tasks.find(
        (task) => task.id === id && task.runCount === times && task.lastRunStatus !== "running",
      ),
    );
  }

  /** Every message that a task sent, by thread. */
  async sent(id) {
    const sent = [];
    for (const { id: threadId } of storedThreads(this.server.home)) {
      const { messages } = await getProjection(this.server.client, threadId);
      for (const message of messages) {
        if (message.scheduledTaskId === id) sent.push({ threadId, text: message.text });
      }
    }
    return sent;
  }
}

export const scheduledFlow = {
  name: "scheduled-tasks",
  threads: true,
  async run({ startPeer }, record) {
    const ids = makeIds();
    const nightly = "scheduled-task:nightly";
    const bound = "scheduled-task:bound";
    const hook = "scheduled-task:hook";
    let server = await startPeer();
    try {
      let tasks = new Tasks(server);
      const workspace = makeGitRepository(NodePath.join(server.tmp, "workspace-scheduled"));
      await createProject(server.client, ids, workspace, "Scheduled");
      const save = (id, fields) =>
        tasks.request("scheduledTasks.upsert", {
          id,
          title: id,
          prompt: `Prompt of ${id}`,
          enabled: true,
          schedule: { type: "interval", everyMs: 3_600_000 },
          projectId: ids.projectId,
          workspaceStrategy: { type: "root" },
          modelSelection: ANSWERS,
          runtimeMode: "full-access",
          interactionMode: "default",
          ...fields,
        });
      record("a new task", summary((await save(nightly)).task));

      const threads = [];
      const starts = [
        ["the next start", {}],
        ["a start of Node alone", { backend: "node" }],
        ["the start after it", {}],
      ];
      for (const [name, options] of starts) {
        const { home, tmp, token } = server;
        await server.stop({ keep: true });
        server = undefined;
        makeDue(home, nightly);
        server = await startPeer({ tmp, token, ...options });
        tasks = new Tasks(server);
        const task = await tasks.ran(nightly, threads.length + 1);
        const sent = await tasks.sent(nightly);
        expectEqual(sent.length, threads.length + 1, `The threads after ${name}`);
        const { threadId } = sent.find((message) => !threads.includes(message.threadId));
        expectEqual(
          (await waitForRun(server.client, threadId, 1)).status,
          "completed",
          `The run after ${name}`,
        );
        threads.push(threadId);
        record(name, summary(task));
      }

      await save(bound, { threadId: threads[0], threadMode: "continue" });
      const { task: ran } = await tasks.request("scheduledTasks.runNow", { id: bound });
      record("a run by hand in a thread", summary(ran));
      const { status } = await waitForRun(server.client, threads[0], 2);
      expectEqual(status, "completed", "The run by hand");
      const { messages } = await getProjection(server.client, threads[0]);
      record(
        "the thread of both tasks",
        messages.map(({ role, text }) => `${role}: ${text}`),
      );

      const { task: hooked } = await save(hook, {
        prompt: "Look at {{body.what}}",
        schedule: {
          type: "webhook",
          signature: null,
          dedupe: { replayKey: "{{headers.x-delivery}}" },
        },
      });
      const call = async (delivery, path = hooked.webhook.path) => {
        const response = await fetch(`${server.origin}${path}`, {
          method: "POST",
          headers: { "content-type": "application/json", "x-delivery": delivery },
          body: JSON.stringify({ what: delivery }),
        });
        await response.text();
        return [response.status, response.headers.get("x-t3-hook-outcome")];
      };
      record("a webhook, twice", [await call("one"), await call("one")]);
      record("the task of the webhook", summary(await tasks.ran(hook, 1)));
      await tasks.request("scheduledTasks.setEnabled", { id: hook, enabled: false });
      record("a webhook of a paused task", await call("two"));
      const [delivered, ...repeated] = await tasks.sent(hook);
      expectEqual(repeated, [], "What the repeated webhook sent");
      // The tag around the data is random.
      record(
        "what the webhook sent",
        delivered.text.replaceAll(/webhook-data-\w+/g, "webhook-data"),
      );
      await waitForRun(server.client, delivered.threadId, 1);

      const refused = async (step, method, payload) => {
        const exit = await server.client.request(method, payload);
        expectEqual(exit._tag, "Failure", step);
        record(step, exit);
      };
      const none = { id: "scheduled-task:none" };
      await refused("a task in a thread that is not there", "scheduledTasks.upsert", {
        id: "scheduled-task:lost",
        title: "Lost",
        prompt: "Lost",
        enabled: true,
        schedule: { type: "interval", everyMs: 3_600_000 },
        projectId: ids.projectId,
        threadId: "thread-that-is-not-there",
        threadMode: "continue",
        workspaceStrategy: { type: "root" },
        modelSelection: ANSWERS,
        runtimeMode: "full-access",
        interactionMode: "default",
      });
      await refused("a webhook task run by hand", "scheduledTasks.runNow", { id: hook });
      await refused("a run of no task", "scheduledTasks.runNow", none);
      await refused("pausing no task", "scheduledTasks.setEnabled", { ...none, enabled: false });
      await refused("a new URL for no task", "scheduledTasks.rotateWebhookToken", none);
      await refused("a new URL for a task without one", "scheduledTasks.rotateWebhookToken", {
        id: nightly,
      });
      record("deleting no task", await server.client.request("scheduledTasks.delete", none));
      const { task: rotated } = await tasks.request("scheduledTasks.rotateWebhookToken", {
        id: hook,
      });
      expect(rotated.webhook.path !== hooked.webhook.path, "A new path");
      record("a task with a new URL", summary(rotated));
      record("the old URL", await call("three"));
      record("the new URL", await call("four", rotated.webhook.path));

      await tasks.request("orchestration.dispatchCommand", {
        type: "thread.delete",
        commandId: "scheduled-delete-thread",
        threadId: threads[0],
      });
      await tasks.until("the end of the task of a deleted thread", (all) =>
        all.every(({ id }) => id !== bound),
      );
      expectEqual((await tasks.sent(nightly)).length, 2, "The threads that are left");
      await tasks.request("scheduledTasks.delete", { id: nightly });
      const left = await tasks.until("the end of the deleted task", (all) =>
        all.every(({ id }) => id !== nightly) ? all : undefined,
      );
      record("the tasks at the end", left.map(summary));
    } finally {
      await server?.stop();
    }
  },
};
