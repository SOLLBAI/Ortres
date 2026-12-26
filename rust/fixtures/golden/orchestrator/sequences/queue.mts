import type { Sequence } from "../recording.mts";
import {
  attached,
  claude,
  codex,
  create,
  ended,
  failed,
  finished,
  message,
  on,
  queue,
  running,
  started,
  working,
} from "./helpers.mts";

const refused = { fails: "OrchestratorDispatchError" };
const other = { instanceId: "codex_alternate", model: "gpt-5.5" };
const deferred = (threadId: string, id: string, fields = {}) =>
  message(threadId, id, {
    dispatchMode: { type: "defer_start", workspaceStrategy: { type: "worktree", baseRef: "main" } },
    ...fields,
  });
const failure = {
  class: "provider_error",
  message: "No such branch.",
  code: null,
  retryable: null,
};

/** What ingestion stores for a steer that its provider has not reported as read. */
function* unread(w: any, id: string): Generator<any, any, any> {
  const { turnItems } = yield* w.projection("a");
  const item = turnItems.find((candidate: any) => candidate.messageId === `message:${id}`);
  const payload = { ...item, status: "pending", completedAt: null };
  yield* w.write([{ type: "turn-item.updated", threadId: "a", runId: item.runId, payload }]);
}

export const queues: ReadonlyArray<Sequence> = [
  {
    name: "starts queued runs one after another",
    from: "runtimeLayer: promotes only one queued run after each terminal run (notification: %s)",
    *run(w) {
      yield* working(w, "a");
      yield* w.dispatch(queue("a", "2", { modelSelection: { ...codex, model: "gpt-5.5" } }));
      yield* w.dispatch(queue("a", "3"));
      yield* ended(w, "a", 1);
      yield* running(w, "a", 2);
      yield* ended(w, "a", 2, "interrupted");
      yield* w.dispatch(on("a", "queue.resume"));
      yield* running(w, "a", 3);
      yield* ended(w, "a", 3);
      yield* w.dispatch(on("a", "queue.resume", {}, "empty"));
    },
  },
  {
    name: "holds the queue after a failure",
    from: "runtimeLayer: handles a queued message after a %s failure",
    *run(w) {
      yield* working(w, "a");
      yield* w.dispatch(queue("a", "2"));
      yield* failed(w, "a", 1, { class: "provider_error", code: "error", message: "Broken" });
      yield* w.call("resumeQueuedRuns");
      yield* w.dispatch(on("a", "queue.resume"));
    },
  },
  {
    name: "pauses only the limited provider",
    from: "runtimeLayer: keeps queued user selections and pauses only the limited provider",
    *run(w) {
      yield* working(w, "a");
      yield* w.dispatch(queue("a", "limited", { modelSelection: codex }));
      yield* w.dispatch(queue("a", "available", { modelSelection: other }));
      const { id: limited } = yield* w.run("a", 2);
      const { id: available } = yield* w.run("a", 3);
      yield* failed(w, "a");
      yield* w.dispatch(on("a", "queue.resume", {}, "limited"), refused);
      yield* w.dispatch(on("a", "queued-run.start", { runId: limited }, "limited"), refused);
      yield* w.call("resumeQueuedRuns");
      yield* w.dispatch(on("a", "queued-run.start", { runId: available }));
    },
  },
  {
    name: "starts, moves and cancels queued runs",
    from: "runtimeLayer: edits and removes queued runs",
    *run(w) {
      yield* started(w, "a");
      for (const id of ["2", "3", "4"]) yield* w.dispatch(queue("a", id));
      const run = (ordinal: number) => `run:thread:a:ordinal:${ordinal}`;
      const reorder = (id: string, runId: string, beforeRunId: string | null) =>
        on("a", "queued-run.reorder", { runId, beforeRunId }, id);
      yield* w.dispatch(reorder("first", run(4), run(2)));
      yield* w.dispatch(reorder("last", run(2), null));
      yield* w.dispatch(reorder("active", run(1), null), refused);
      yield* w.dispatch(reorder("before-active", run(2), run(1)), refused);
      yield* w.dispatch(on("a", "queued-run.start", { runId: run(3) }), refused);
      yield* w.dispatch(on("a", "queued-run.cancel", { runId: run(4) }));
      yield* w.dispatch(on("a", "queued-run.cancel", { runId: run(4) }, "again"), refused);
      yield* attached(w, "a");
      yield* running(w, "a");
      yield* w.dispatch(on("a", "thread.stop"));
      yield* ended(w, "a", 1, "interrupted");
      yield* w.dispatch(on("a", "queued-run.start", { runId: run(2) }, "chosen"));
    },
  },
  {
    name: "prepares a worktree before the run starts",
    from: "Orchestrator.ts: Orchestrator.dispatchPreparedRunRelease",
    *run(w) {
      yield* w.project("p");
      yield* w.dispatch(create("a"));
      yield* w.dispatch(deferred("a", "1"));
      yield* w.dispatch(queue("a", "2"));
      const runId = "run:thread:a:ordinal:1";
      const prepared = (step: string, fields = {}, id = "") =>
        on("a", `prepared-run.${step}`, { runId, ...fields }, id);
      yield* w.dispatch(prepared("progress", { phase: "worktree" }, "worktree"));
      yield* w.dispatch(prepared("progress", { phase: "setup" }, "setup"));
      yield* w.dispatch(prepared("fail", { failure }));
      yield* w.dispatch(prepared("release", {}, "failed"), refused);
      yield* w.dispatch(on("a", "queue.resume"), refused);
      yield* w.dispatch(prepared("retry"));
      yield* w.dispatch(prepared("retry", {}, "again"), refused);
      yield* w.dispatch(on("a", "thread.metadata.update", { worktreePath: "/work/tree" }));
      yield* w.dispatch(prepared("release"));
      yield* w.dispatch(prepared("progress", { phase: "setup" }, "late"), refused);
    },
  },
  {
    name: "resumes queues after a restart",
    from: "Orchestrator.ts: Orchestrator.startNextQueuedRun",
    *run(w) {
      for (const threadId of ["a", "b"]) {
        const active = yield* started(w, threadId);
        yield* w.dispatch(queue(threadId, `${threadId}-2`));
        const payload = { ...active, status: "completed", completedAt: w.now() };
        const command = `command:runtime-reconcile:${threadId}`;
        yield* w.write([{ type: "run.updated", threadId, payload }], command);
      }
      const held = yield* w.run("b", 2);
      const payload = { ...held, queueHeld: true };
      yield* w.write([{ type: "run.updated", threadId: "b", payload }]);
      yield* w.call("resumeQueuedRuns");
      yield* w.call("resumeQueuedRuns");
    },
  },
  {
    name: "a queued run moves to another provider",
    from: "runtimeLayer: starts an edited queued run on the provider and model it was edited to",
    *run(w) {
      yield* working(w, "a");
      yield* w.dispatch(queue("a", "other", { modelSelection: other }));
      yield* ended(w, "a");
      yield* attached(w, "a", 2);
      yield* running(w, "a", 2);
      yield* ended(w, "a", 2);
    },
  },
  {
    name: "a queued run on a provider that is gone fails",
    from: "Orchestrator.ts: Orchestrator.failQueuedRunStart",
    *run(w) {
      yield* finished(w, "a");
      yield* w.dispatch(message("a", "2"));
      yield* w.dispatch(queue("a", "3"));
      const run = yield* w.run("a", 3);
      const modelSelection = { instanceId: "missing", model: "gone" };
      const payload = { ...run, modelSelection, providerInstanceId: "missing" };
      yield* w.write([{ type: "run.updated", threadId: "a", payload }]);
      yield* running(w, "a", 2);
      yield* ended(w, "a", 2);
    },
  },
  {
    name: "a steer that nobody read runs next",
    from: "ClaudeAutomaticDelivery.integration: handles an unread steer when %s",
    *run(w) {
      yield* working(w, "a", { modelSelection: claude });
      const steer = { deliveryIntent: "steer" };
      yield* w.dispatch(message("a", "first", steer));
      yield* unread(w, "first");
      yield* w.dispatch(queue("a", "queued"));
      yield* w.dispatch(message("a", "second", steer));
      yield* unread(w, "second");
      yield* ended(w, "a", 1);
      yield* attached(w, "a", 3);
      yield* running(w, "a", 3);
      yield* w.dispatch(message("a", "third", steer));
      yield* unread(w, "third");
      yield* w.dispatch(on("a", "thread.stop"));
      yield* ended(w, "a", 3, "interrupted");
    },
  },
  {
    name: "releases what agents sent once a later run completes",
    from: "runtimeLayer: releases held agent messages once a later run completes, not the user's",
    *run(w) {
      const agent = { createdBy: "agent", creationSource: "mcp" };
      yield* working(w, "a");
      yield* w.dispatch(queue("a", "user"));
      yield* w.dispatch(queue("a", "agent", agent));
      yield* w.dispatch(on("a", "thread.stop"));
      yield* ended(w, "a", 1, "interrupted");
      yield* w.dispatch(message("a", "goes-on", agent));
      yield* running(w, "a", 4);
      yield* ended(w, "a", 4);
    },
  },
];
