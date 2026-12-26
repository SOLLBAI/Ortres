import type { Sequence } from "../recording.mts";
import {
  attached,
  claude,
  create,
  ended,
  failed,
  finished,
  item,
  message,
  nativeSubagent,
  on,
  providerThread,
  queue,
  running,
  started,
  working,
} from "./helpers.mts";

const refused = { fails: "OrchestratorDispatchError" };
const stop = (threadId: string, id = "", fields = {}) => on(threadId, "thread.stop", fields, id);
const watch = (threadId: string, id = "") =>
  on(
    threadId,
    "thread.pull-request.watch",
    {
      host: "github.com",
      repository: "owner/repository",
      number: 24,
      watching: true,
      link: { url: "https://github.com/owner/repository/pull/24", source: "agent" },
    },
    id,
  );
const notice = (creationSource: string) => ({
  createdBy: "agent",
  creationSource,
  notification: {
    source: { kind: "background_task" },
    outcome: "updated",
    summary: "Background activity updated",
  },
});

export const stops: ReadonlyArray<Sequence> = [
  {
    name: "stops a running turn and holds its queue",
    from: "ThreadStop: an agent's auto send queues behind a run that is still stopping instead of steering it",
    *run(w) {
      yield* working(w, "a");
      yield* w.dispatch(watch("a"));
      yield* w.dispatch(queue("a", "before"));
      yield* w.dispatch(stop("a"));
      yield* w.dispatch(watch("a", "late"), refused);
      const agent = { createdBy: "agent", creationSource: "mcp" };
      yield* w.dispatch(queue("a", "after", agent));
      yield* w.dispatch(stop("a", "again", { reason: "Enough" }));
      yield* ended(w, "a", 1, "interrupted");
      yield* w.dispatch(on("a", "queue.resume"));
    },
  },
  {
    name: "a user's message after a stop releases the queue",
    from: "ThreadStop: a message the user sends after Stop releases the held queue; an agent's does not",
    *run(w) {
      yield* started(w, "a");
      yield* w.dispatch(queue("a", "held"));
      yield* w.dispatch(stop("a"));
      yield* w.dispatch(queue("a", "agent", { createdBy: "agent", creationSource: "mcp" }));
      yield* running(w, "a", 3);
      yield* ended(w, "a", 3);
      yield* w.dispatch(message("a", "back"));
    },
  },
  {
    name: "stopping cancels a provider's own notices",
    from: "ThreadStop: cancels buffered wakes and preserves durable queued messages",
    *run(w) {
      yield* started(w, "a");
      yield* w.dispatch(queue("a", "provider", notice("provider")));
      yield* w.dispatch(queue("a", "server", notice("server")));
      const { id: runId } = yield* w.run("a");
      yield* w.dispatch(on("a", "run.interrupt", { runId, holdQueue: true, reason: "Enough" }));
    },
  },
  {
    name: "stops an idle thread",
    from: "ThreadStop: thread.stop ends an idle thread's watches and accepts a thread with nothing to stop",
    *run(w) {
      yield* w.project("p");
      yield* w.dispatch(create("a"));
      yield* w.dispatch(watch("a"));
      yield* w.dispatch(stop("a"));
      yield* w.dispatch(stop("a", "again"));
      yield* w.dispatch(on("missing", "thread.stop"), { fails: "OrchestratorProjectionError" });
    },
  },
  {
    name: "a stop reaches a run that ended",
    from: "ThreadStop: a completed watch records whether it ended through Stop",
    *run(w) {
      yield* finished(w, "a");
      yield* w.dispatch(watch("a"));
      yield* w.dispatch(stop("a"));
      yield* w.dispatch(watch("a", "late"), refused);
    },
  },
  {
    name: "stops a turn whose session is gone",
    from: "ThreadStop: thread.stop marks a turn it cannot interrupt so a late agent watch is refused",
    *run(w) {
      yield* started(w, "a");
      yield* running(w, "a");
      yield* w.dispatch(stop("a"));
    },
  },
  {
    name: "interrupts a run",
    from: "runtimeLayer: keeps the queue after a user interrupts the active run",
    *run(w) {
      const run = yield* started(w, "a");
      const interrupt = (id: string, runId: string, fields = {}) =>
        on("a", "run.interrupt", { runId, ...fields }, id);
      yield* w.dispatch(interrupt("missing", "run:none"), refused);
      yield* attached(w, "a");
      yield* running(w, "a");
      yield* w.dispatch(interrupt("live", run.id));
      yield* ended(w, "a", 1, "interrupted");
      yield* w.dispatch(interrupt("ended", run.id), refused);
    },
  },
  {
    name: "flags an unanswered stop until a force stop",
    from: "ThreadStop: an unanswered Stop is flagged until Force stop ends the run with its own reason",
    *run(w) {
      const run = yield* working(w, "a");
      const target = { providerThreadId: run.providerThreadId, providerTurnId: "turn:a:1" };
      yield* w.dispatch(on("a", "thread.interrupt.unresponsive", target, "early"));
      yield* w.dispatch(stop("a"));
      yield* w.dispatch(on("a", "thread.interrupt.unresponsive", target));
      yield* w.dispatch(on("a", "thread.interrupt.unresponsive", target, "again"));
      const reason = "Force stopped by user";
      yield* w.dispatch(on("a", "thread.background-work.settle", { ...target, reason }));
      yield* w.dispatch(on("a", "thread.interrupt.unresponsive", target, "late"));
    },
  },
  {
    name: "stops a run whose provider turn is complete",
    from: "Orchestrator.ts: Orchestrator.settleInterruptedRun",
    *run(w) {
      const run = yield* working(w, "a");
      const { providerTurns, attempts } = yield* w.projection("a");
      const end = { status: "completed", completedAt: w.now() };
      yield* w.write([
        { type: "provider-turn.updated", threadId: "a", payload: { ...providerTurns[0], ...end } },
        { type: "run-attempt.updated", threadId: "a", payload: { ...attempts[0], ...end } },
      ]);
      yield* item(w, "a", 1, "assistant_message", {
        status: "running",
        completedAt: null,
        messageId: "message:answer",
        text: "Half an answer",
        streaming: true,
      });
      const { providerSessions } = yield* w.projection("a");
      yield* w.session(providerSessions[0].id, null);
      yield* w.dispatch(stop("a"));
      yield* w.dispatch(on("a", "run.interrupt", { runId: run.id }, "late"), refused);
    },
  },
  {
    name: "stops work in the background",
    from: "Orchestrator.control-reads: settles only the stopped run's background work, once",
    *run(w) {
      const run = yield* finished(w, "a", { modelSelection: claude });
      const pendingBackgroundTasks = [{ taskId: "task", kind: "background_task" }];
      const thread = yield* providerThread(w, "a", 1, { pendingBackgroundTasks });
      yield* item(w, "a", 1, "command_execution", {
        status: "running",
        completedAt: null,
        providerTurnId: "turn:a:1",
        input: "sleep 100",
      });
      yield* w.session(thread.providerSessionId, {
        instanceId: "claude",
        backgroundWork: [thread.id],
      });
      yield* w.dispatch(stop("a"));
      const target = { providerThreadId: thread.id, providerTurnId: "turn:a:1" };
      yield* w.dispatch(on("a", "thread.background-work.settle", target, "still-working"));
      yield* w.session(thread.providerSessionId, { instanceId: "claude" });
      yield* w.dispatch(on("a", "thread.background-work.settle", target, "done"));
      yield* w.dispatch(on("a", "run.interrupt", { runId: run.id }, "nothing"), refused);
    },
  },
  {
    name: "stops a provider's own task",
    from: "ThreadStop: a native child Stop only settles a confirmed %s outcome and preserves its owner and sibling",
    *run(w) {
      const run = yield* working(w, "a", { modelSelection: claude });
      yield* nativeSubagent(w, "a", 1, "task");
      yield* nativeSubagent(w, "a", 1, "sibling");
      const stopTask = (subagentId: string, id = subagentId) =>
        on("a", "subagent.stop", { runId: run.id, subagentId }, id);
      yield* w.dispatch(stopTask("missing"), refused);
      yield* w.dispatch(stopTask("task"));
      const settled = (id: string, stoppedAt: unknown, status: string) =>
        on(
          "a",
          "thread.background-work.settle",
          {
            providerThreadId: run.providerThreadId,
            providerTurnId: "turn:a:1",
            subagent: {
              id: "task",
              stoppedAt,
              outcome: { status, completedAt: w.now(), result: "Half" },
            },
          },
          id,
        );
      yield* w.dispatch(
        settled("older", w.DateTime.makeUnsafe("2026-05-01T00:00:00.000Z"), "failed"),
      );
      yield* w.dispatch(settled("stopped", w.now(), "cancelled"));
      yield* w.dispatch(stopTask("task", "again"));
      yield* ended(w, "a", 1, "interrupted");
      yield* w.dispatch(stop("a"));
    },
  },
  {
    name: "a task on another provider cannot be stopped",
    from: "Orchestrator.ts: Orchestrator.dispatchSubagentStop",
    *run(w) {
      const run = yield* working(w, "a");
      yield* nativeSubagent(w, "a", 1, "task");
      yield* w.dispatch(on("a", "subagent.stop", { runId: run.id, subagentId: "task" }), refused);
      yield* w.dispatch(stop("a"));
    },
  },
  {
    name: "a stop turns off waiting for a usage limit",
    from: "Orchestrator.ts: OrchestratorV2.autoArmLimitRecovery",
    *run(w) {
      const run = yield* working(w, "a");
      yield* w.dispatch(queue("a", "held"));
      yield* failed(w, "a", 1, { resetAt: "2026-05-01T05:00:00.000Z" });
      yield* w.dispatch(stop("a"));
      const recovery = { runId: run.id, resetAt: "2026-05-01T05:00:00.000Z", snooze: true };
      const arm = { commandId: "arm", threadId: "a", limitRecovery: recovery };
      yield* w.call("autoArmLimitRecovery", [arm]);
      const later = { ...recovery, resetAt: "2026-05-01T06:00:00.000Z" };
      yield* w.call(
        "autoArmLimitRecovery",
        [{ ...arm, commandId: "arm:later", limitRecovery: later }],
        refused,
      );
      yield* w.dispatch(on("a", "queue.resume"), refused);
    },
  },
  {
    name: "rolls back a conversation",
    from: "Orchestrator.ts: Orchestrator.dispatchCheckpointRollback",
    *run(w) {
      yield* finished(w, "a");
      yield* w.dispatch(message("a", "2"));
      yield* running(w, "a", 2);
      yield* ended(w, "a", 2);
      const { checkpoints } = yield* w.projection("a");
      const { id: checkpointId, scopeId } = checkpoints[0];
      const rollback = (id: string, fields = {}) =>
        on(
          "a",
          "checkpoint.rollback",
          { scopeId, checkpointId, restoreFiles: false, ...fields },
          id,
        );
      yield* w.dispatch(rollback("missing", { checkpointId: "none" }), refused);
      yield* w.dispatch(rollback("scope", { scopeId: "none" }), refused);
      yield* w.dispatch(rollback("shared", { restoreFiles: true }), refused);
      yield* w.dispatch(rollback("conversation"));
      const fail = (requestId: string) =>
        on("a", "checkpoint.rollback.fail", { requestId, message: "It broke." }, requestId);
      yield* w.dispatch(fail("another"), refused);
      yield* w.dispatch(fail("checkpoint.rollback:a:conversation"));
    },
  },
];
