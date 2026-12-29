/**
 * Workflows: a webhook starts runs that walk steps and ask a question, and the journal keeps
 * every step from running twice across pause/resume, a server restart and a change of who runs them.
 */
import * as NodePath from "node:path";
import * as NodeSqlite from "node:sqlite";

import { sleep, unwrapExit } from "./harness.mjs";
import { expect, expectEqual } from "./thread-flows.mjs";
import { workflowStore } from "./thread-tables.mjs";

const WAIT_MS = 60_000;
const HOOK_ID = "wf-flow.run";

const DEFINITION = `
const { workflow, step, ask, stop, store, webhook, WebhookRequest } = T3;
const counts = store.entry("workflow-flow:counts", Schema.Record(Schema.String, Schema.Number));
const bump = (name) =>
  step(name, { returns: Schema.Number }, Effect.gen(function* () {
    const next = yield* counts.update((current) => {
      const value = Option.getOrElse(current, () => ({}));
      return { ...value, [name]: (value[name] ?? 0) + 1 };
    });
    return Option.getOrThrow(next)[name];
  }));
export default workflow("flow", {
  version: 1,
  payload: WebhookRequest,
  returns: Schema.Number,
  triggers: [webhook("run", { key: (request) => JSON.parse(request.body).key })],
  asks: { approval: "Approval" },
}, Effect.fn(function* (request) {
  const input = JSON.parse(request.body);
  const first = yield* bump("start");
  if (input.mode === "cancel") {
    yield* ask("approve", { title: "Cancel me?", choices: ["Yes"], kind: "approval" });
    return yield* stop("cancelled");
  }
  if (input.mode === "pause") {
    const name = "retry " + input.key;
    const retry = yield* step("retry", { returns: Schema.Number }, Effect.gen(function* () {
      const next = yield* counts.update((current) => {
        const value = Option.getOrElse(current, () => ({}));
        return { ...value, [name]: (value[name] ?? 0) + 1 };
      });
      const count = Option.getOrThrow(next)[name];
      if (count === 1) return yield* Effect.fail("try again");
      return count;
    }));
    return first + retry;
  }
  const answer = yield* ask("approve", {
    title: "Continue?",
    choices: ["Yes", "No"],
    kind: "approval",
  });
  if (Option.isNone(answer) || answer.value.choice !== "Yes") return yield* stop("declined");
  const last = yield* bump("last");
  return first + last;
}));
`;

async function until(what, find) {
  const deadline = Date.now() + WAIT_MS;
  for (;;) {
    const found = await find();
    if (found !== undefined) return found;
    expect(Date.now() < deadline, `Timed out waiting for ${what}`);
    await sleep(100);
  }
}

function hookToken(home) {
  const database = new NodeSqlite.DatabaseSync(NodePath.join(home, "userdata", "statev2.sqlite"), {
    readOnly: true,
    timeout: 5000,
  });
  try {
    return database.prepare("SELECT token FROM workflow_hooks WHERE hook_id = ?").get(HOOK_ID)
      ?.token;
  } finally {
    database.close();
  }
}

const summarize = (detail) => ({
  status: detail.run.status,
  detail: detail.run.detail,
  pauses: detail.run.pauses,
  result: detail.run.result,
  steps: detail.steps.map(({ name, kind, status, attempts, result }) => ({
    name,
    kind,
    status,
    attempts,
    result,
  })),
});

export const workflowFlow = {
  name: "workflow-flow",
  threads: true,
  async run({ startPeer }, record) {
    let server = await startPeer();
    try {
      const enable = async (client) =>
        unwrapExit(
          await client.request("server.updateSettings", { patch: { workflowsEnabled: true } }),
          "server.updateSettings",
        );
      await enable(server.client);
      await until("the workflow definition to load", async () => {
        const exit = await server.client.request("workflows.saveDefinition", {
          name: "flow.ts",
          source: DEFINITION,
        });
        if (exit?._tag !== "Success") return undefined;
        if (!exit.value.changed) return undefined;
        expectEqual(exit.value.problems, [], "Definition problems");
        return exit.value;
      });
      const token = await until("the workflow hook to be stored", async () => {
        const found = hookToken(server.home);
        return found === undefined ? undefined : found;
      });
      const deliver = async (body) => {
        const response = await fetch(
          `${server.origin}/api/hooks/${encodeURIComponent(HOOK_ID)}/${encodeURIComponent(token)}`,
          {
            method: "POST",
            headers: { "content-type": "application/json" },
            body: JSON.stringify(body),
          },
        );
        const payload = await response.json();
        expectEqual(response.status, 202, `Hook delivery for ${body.key}`);
        return payload.runId;
      };
      const detail = async (runId) => {
        const exit = await server.client.request("workflows.get", { runId });
        return exit?._tag === "Success" ? exit.value : undefined;
      };
      const waitRun = (runId, holds, what) =>
        until(what, async () => {
          const found = await detail(runId);
          return found !== undefined && holds(found) ? found : undefined;
        });
      const request = async (method, payload) =>
        unwrapExit(await server.client.request(method, payload), method);

      // A run walks its steps and asks a question.
      const asked = await deliver({ key: "ask", mode: "ask" });
      const waiting = await waitRun(asked, (found) => found.run.status === "waiting", "ask");
      record("waiting for an answer", summarize(waiting));
      await request("workflows.answer", { runId: asked, name: "approve", choice: "Yes" });
      const answered = await waitRun(
        asked,
        (found) => found.run.status === "completed",
        "completed after answer",
      );
      record("answered", summarize(answered));
      record("counts after answer", workflowStore(server.home));

      // A waiting run can be cancelled.
      const cancelledId = await deliver({ key: "cancel", mode: "cancel" });
      await waitRun(cancelledId, (found) => found.run.status === "waiting", "cancel wait");
      await request("workflows.cancel", { runId: cancelledId, reason: "scenario cancel" });
      const cancelled = await waitRun(
        cancelledId,
        (found) => found.run.status === "cancelled",
        "cancelled",
      );
      record("cancelled", summarize(cancelled));

      // A failed step pauses the run; resuming retries only that step.
      const pausedId = await deliver({ key: "pause", mode: "pause" });
      const paused = await waitRun(pausedId, (found) => found.run.status === "paused", "paused");
      record("paused", summarize(paused));
      await request("workflows.resume", { runId: pausedId });
      const resumed = await waitRun(
        pausedId,
        (found) => found.run.status === "completed",
        "resumed",
      );
      record("resumed", summarize(resumed));
      record("counts after resume", workflowStore(server.home));

      // A waiting run survives a restart; its steps do not run again.
      const restartedId = await deliver({ key: "restart", mode: "ask" });
      await waitRun(restartedId, (found) => found.run.status === "waiting", "restart wait");
      const beforeRestart = workflowStore(server.home);
      record("counts before restart", beforeRestart);
      const { home, tmp, token: serverToken } = server;
      await server.stop({ keep: true });
      server = await startPeer({ tmp, token: serverToken });
      await enable(server.client);
      const reopened = await waitRun(
        restartedId,
        (found) => found.run.status === "waiting",
        "waiting after restart",
      );
      record("after restart", summarize(reopened));
      expectEqual(workflowStore(server.home), beforeRestart, "Counts across restart");
      await request("workflows.answer", { runId: restartedId, name: "approve", choice: "Yes" });
      const restartedDone = await waitRun(
        restartedId,
        (found) => found.run.status === "completed",
        "completed after restart",
      );
      record("counts after restart", workflowStore(server.home));
      record("completed after restart", summarize(restartedDone));
      expectEqual(home, server.home, "Restarted home");

      // Runs under way go on with whoever runs the threads next, and no step is done again.
      const owners = [
        ["Node, started by ortresd", { backend: "ortresd", rustOrchestrator: false }],
        ["ortresd", { backend: "ortresd", rustOrchestrator: true }],
        ["Node alone", { backend: "node" }],
        ["ortresd again", { backend: "ortresd", rustOrchestrator: true }],
        ["Node alone after a crash", { backend: "node" }, { hard: true }],
        ["ortresd after a crash", { backend: "ortresd", rustOrchestrator: true }, { hard: true }],
        [
          "Node, started by ortresd after a crash",
          { backend: "ortresd", rustOrchestrator: false },
          { hard: true },
        ],
      ];
      for (const [owner, options, stop] of owners) {
        const askedId = await deliver({ key: `ask ${owner}`, mode: "ask" });
        await waitRun(askedId, (found) => found.run.status === "waiting", `wait before ${owner}`);
        const failedId = await deliver({ key: `pause ${owner}`, mode: "pause" });
        await waitRun(failedId, (found) => found.run.status === "paused", `pause before ${owner}`);
        const before = workflowStore(server.home);
        await server.stop({ keep: true, ...stop });
        server = await startPeer({ tmp, token: serverToken, ...options });
        await enable(server.client);
        await request("workflows.answer", { runId: askedId, name: "approve", choice: "Yes" });
        const done = await waitRun(
          askedId,
          (found) => found.run.status === "completed",
          `completed with ${owner}`,
        );
        record(`completed with ${owner}`, summarize(done));
        const stillPaused = await detail(failedId);
        record(`still paused with ${owner}`, summarize(stillPaused));
        await request("workflows.resume", { runId: failedId });
        const retried = await waitRun(
          failedId,
          (found) => found.run.status === "completed",
          `resumed with ${owner}`,
        );
        record(`resumed with ${owner}`, summarize(retried));
        // The run that is compared with changes hands too, so a step done twice shows only here.
        const [was, is] = [before, workflowStore(server.home)].map(([counts]) => counts.value);
        const retry = `retry pause ${owner}`;
        const once = { ...was, last: was.last + 1, [retry]: was[retry] + 1 };
        expectEqual(is, once, `Steps done with ${owner}`);
      }
    } finally {
      await server?.stop();
    }
  },
};
