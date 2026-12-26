import type { Sequence } from "../recording.mts";
import {
  answers,
  attached,
  delegated,
  ended,
  message,
  on,
  queue,
  replied,
  running,
  started,
  working,
} from "./helpers.mts";

const refused = { fails: "OrchestratorDispatchError" };
const always = { completionWake: "always" };
const runOf = (threadId: string, ordinal: number) => `run:thread:${threadId}:ordinal:${ordinal}`;
const about = (type: string, taskId: string, fields = {}, id = "") => ({
  type: `delegated_task.${type}`,
  commandId: `${type}${id && `:${id}`}`,
  parentThreadId: "a",
  taskId,
  ...fields,
});
const acknowledge = (taskId: string, observedByRunId: string | null, id = "") =>
  about("completion-delivery.acknowledge", taskId, { observedByRunId }, id);

/** The open delivery of thread `a`, and the run whose tasks it is about. */
function* delivery(w: any): Generator<any, any, any> {
  const { runs } = yield* w.projection("a");
  const { id: parentRunId, delegatedCompletion } = runs.findLast(
    (run: any) => run.delegatedCompletion?.delivery != null,
  );
  return { parentRunId, ...delegatedCompletion.delivery };
}

/** Sends the message that `ProviderContinuationService` sends for the open delivery. */
function* woken(w: any, fails?: string): Generator<any, any, any> {
  const { parentRunId, generation, messageId, taskIds } = yield* delivery(w);
  yield* w.dispatch(
    queue("a", `wake-${parentRunId.split(":").at(-1)}-${generation}`, {
      createdBy: "agent",
      creationSource: "server",
      messageId,
      delegatedCompletion: { parentRunId, generation, taskIds },
    }),
    fails === undefined ? {} : { fails },
  );
  return messageId;
}

/** Ends a run in a command whose events the orchestrator leaves to its recovery. */
function* unseen(w: any, threadId: string, status: string, ordinal = 1): Generator<any, any, any> {
  const run = yield* w.run(threadId, ordinal);
  const payload = { ...run, status, completedAt: w.now() };
  yield* w.write(
    [{ type: "run.updated", threadId, runId: run.id, payload }],
    `command:runtime-reconcile:${run.id}`,
  );
}

export const results: ReadonlyArray<Sequence> = [
  {
    name: "a finished task wakes its parent",
    from: "DelegatedCompletionDelivery: wakes the parent for a settled_only result with a running continuation: %s",
    *run(w) {
      yield* working(w, "a");
      const { taskId, child } = yield* delegated(w, "a", "x", always);
      yield* ended(w, "a");
      yield* w.call("delegatedTaskResultPending", [child, taskId]);
      yield* answers(w, child);
      yield* w.call("delegatedTaskResultPending", [child, taskId]);
      const messageId = yield* woken(w);
      yield* w.dispatch(
        queue("a", "again", {
          createdBy: "agent",
          creationSource: "server",
          messageId,
          delegatedCompletion: { parentRunId: runOf("a", 1), generation: 1, taskIds: [taskId] },
        }),
        refused,
      );
      yield* running(w, "a", 2);
      yield* w.dispatch(on("a", "notification.delivery.accept", { messageId }));
      yield* ended(w, "a", 2);
      yield* w.dispatch(acknowledge(taskId, runOf("a", 2)));
    },
  },
  {
    name: "a result waits for the run that asked for it",
    from: "DelegatedCompletionDelivery: treats repeated acknowledge and dispose with distinct command IDs as successful no-ops",
    *run(w) {
      yield* working(w, "a");
      const { taskId, child } = yield* delegated(w, "a", "x", { completionWake: "settled_only" });
      const second = yield* delegated(w, "a", "y");
      yield* answers(w, child);
      yield* w.dispatch(acknowledge(taskId, null, "unobserved"));
      yield* w.dispatch(acknowledge(taskId, runOf("a", 1), "first"));
      yield* w.dispatch(acknowledge(taskId, runOf("a", 1), "again"));
      yield* w.dispatch(about("completion-delivery.dispose", second.taskId));
      yield* w.dispatch(about("completion-delivery.dispose", second.taskId, {}, "again"));
      yield* w.dispatch(acknowledge("none", null, "missing"), refused);
      yield* answers(w, second.child);
      yield* ended(w, "a");
    },
  },
  {
    name: "results that wait together are told together",
    from: "DelegatedCompletionDelivery: acknowledging a queued wake's results rewrites it, then cancels it",
    *run(w) {
      yield* started(w, "a");
      const x = yield* delegated(w, "a", "x", always);
      const y = yield* delegated(w, "a", "y", always);
      yield* answers(w, x.child);
      yield* woken(w);
      yield* answers(w, y.child, 1, "failed");
      yield* w.dispatch(acknowledge(x.taskId, runOf("a", 1), "x"));
      yield* w.dispatch(acknowledge(y.taskId, runOf("a", 1), "y"));
      yield* running(w, "a");
      yield* ended(w, "a");
    },
  },
  {
    name: "a result joins the turn that waits for it",
    from: "DelegatedCompletionDelivery: acceptance batches pending siblings without acknowledging their results",
    *run(w) {
      yield* working(w, "a");
      const x = yield* delegated(w, "a", "x", always);
      const y = yield* delegated(w, "a", "y", always);
      yield* answers(w, x.child);
      const messageId = yield* woken(w);
      yield* answers(w, y.child);
      yield* w.dispatch(on("a", "notification.delivery.accept", { messageId }));
      yield* w.dispatch(on("a", "notification.delivery.accept", { messageId: "none" }, "none"));
      yield* woken(w);
      yield* ended(w, "a");
    },
  },
  {
    name: "a wake that is stopped takes its results with it",
    from: "DelegatedCompletionDelivery: interrupting a completion wake disposes both cohorts without reviving them on late results",
    *run(w) {
      yield* working(w, "a");
      const x = yield* delegated(w, "a", "x", always);
      const y = yield* delegated(w, "a", "y", always);
      yield* ended(w, "a");
      yield* answers(w, x.child);
      yield* woken(w);
      yield* running(w, "a", 2);
      yield* w.dispatch(on("a", "thread.stop"));
      yield* ended(w, "a", 2, "interrupted");
      yield* answers(w, y.child);
    },
  },
  {
    name: "a wake policy changes while a task runs",
    from: "DelegatedCompletionDelivery: does not re-offer when wake-policy upgrades after delivered ownership settled",
    *run(w) {
      yield* started(w, "a");
      const { taskId, child } = yield* delegated(w, "a", "x", { completionWake: "settled_only" });
      const policy = (completionWake: string, id: string, task = taskId) =>
        about("wake-policy", task, { completionWake }, id);
      yield* w.dispatch(policy("always", "always"));
      yield* w.dispatch(policy("always", "same"), refused);
      yield* w.dispatch(policy("always", "missing", "none"), refused);
      yield* w.dispatch(policy("settled_only", "settled"));
      yield* answers(w, child);
      yield* w.dispatch(policy("always", "late"));
    },
  },
  {
    name: "a task is asked again",
    from: "DelegatedCompletionDelivery: delivers a %s follow-up independently of the original task",
    *run(w) {
      yield* working(w, "a");
      const { child } = yield* delegated(w, "a", "x", always);
      yield* answers(w, child);
      yield* w.dispatch(
        message(child, "more", {
          createdBy: "agent",
          creationSource: "mcp",
          senderThreadId: "a",
          deliveryIntent: "auto",
        }),
      );
      yield* ended(w, "a");
      yield* running(w, child, 2);
      yield* w.dispatch(queue(child, "user"));
      yield* replied(w, child, 2, "More.");
      yield* ended(w, child, 2);
      yield* running(w, child, 3);
      yield* ended(w, child, 3);
    },
  },
  {
    name: "cancels a task",
    from: "DelegatedCompletionDelivery: cancelling a task whose child already finished keeps its completed result",
    *run(w) {
      yield* working(w, "a");
      const x = yield* delegated(w, "a", "x", always);
      const y = yield* delegated(w, "a", "y", always);
      yield* answers(w, x.child);
      const cancel = ({ taskId, child }: any, stopDescendants: ReadonlyArray<any> = []) =>
        w.call("cancelDelegatedTask", [
          { parentThreadId: "a", taskId, command: on(child, "thread.stop"), stopDescendants },
        ]);
      yield* cancel(x);
      yield* attached(w, y.child);
      yield* running(w, y.child);
      const inner = yield* delegated(w, y.child, "z");
      yield* cancel(y, [on(inner.child, "thread.stop")]);
      yield* ended(w, y.child, 1, "interrupted");
    },
  },
  {
    name: "a stop reaches the tasks of a run",
    from: "DelegatedCompletionDelivery: reports a child its parent's Stop reached as interrupted",
    *run(w) {
      yield* working(w, "a");
      const x = yield* delegated(w, "a", "x", always);
      const y = yield* delegated(w, "a", "y");
      yield* w.dispatch(on("a", "run.interrupt", { runId: runOf("a", 1), holdQueue: true }));
      yield* w.runEffect("provider-turn.start");
      yield* w.dispatch(on(x.child, "thread.stop"));
      yield* ended(w, "a", 1, "interrupted");
      yield* answers(w, y.child);
    },
  },
  {
    name: "settling drops the results nobody read",
    from: "DelegatedCompletionDelivery: settling with a queued completion wake disposes its running siblings",
    *run(w) {
      yield* working(w, "a");
      const x = yield* delegated(w, "a", "x", always);
      const y = yield* delegated(w, "a", "y", always);
      yield* ended(w, "a");
      yield* w.dispatch(on("a", "thread.archive"), refused);
      yield* w.dispatch(message("a", "user"));
      yield* answers(w, x.child);
      yield* running(w, "a", 2);
      yield* w.dispatch(on("a", "thread.stop"));
      yield* ended(w, "a", 2, "interrupted");
      yield* w.dispatch(on("a", "thread.settle"));
      yield* answers(w, y.child);
    },
  },
  {
    name: "a restart finds the results it had not told",
    from: "DelegatedCompletionDelivery: recovers an unpublished child failure after its completion delivery was disposed",
    *run(w) {
      yield* working(w, "a");
      const { taskId, child } = yield* delegated(w, "a", "x", always);
      const y = yield* delegated(w, "a", "y", always);
      yield* attached(w, child);
      yield* running(w, child);
      yield* replied(w, child);
      yield* unseen(w, child, "completed");
      yield* unseen(w, y.child, "failed");
      yield* unseen(w, "a", "completed");
      yield* w.dispatch(about("completion-delivery.dispose", y.taskId));
      yield* w.call("recoverDelegatedTasks");
      yield* w.call("recoverDelegatedTasks");
      yield* woken(w);
      yield* unseen(w, "a", "failed", 2);
      yield* w.call("recoverDelegatedTask", ["a", { completedRunId: runOf("a", 2) }]);
      yield* w.call("recoverDelegatedTask", [child]);
      yield* w.call("recoverDelegatedTask", [child, { sourceRunId: runOf(child, 1) }]);
      yield* w.dispatch(acknowledge(taskId, null));
    },
  },
  {
    name: "a task's question that was answered wakes nobody",
    from: "Orchestrator.control-reads: drops a stale question wake (missed terminal event: %s)",
    *run(w) {
      yield* working(w, "a");
      const { taskId, child } = yield* delegated(w, "a", "x");
      yield* ended(w, "a");
      const asks = (id: string, task = taskId) =>
        queue("a", id, {
          createdBy: "agent",
          creationSource: "server",
          notification: {
            source: { kind: "delegated_task", taskIds: [task] },
            outcome: "updated",
            summary: "A task asks",
          },
        });
      yield* w.dispatch(asks("stale"));
      yield* w.dispatch(asks("unknown", "none"));
      yield* answers(w, child);
      yield* w.dispatch(asks("done"));
    },
  },
];
