import type { Sequence } from "../orchestrator/recording.mts";
import {
  asked,
  attached,
  claude,
  create,
  delegated,
  ended,
  failed,
  finished,
  item,
  message,
  nativeSubagent,
  on,
  providerThread,
  queue,
  replied,
  running,
  started,
  working,
} from "../orchestrator/sequences/helpers.mts";

type Any = any;

const continues = { settings: { continueThreadsAfterServerUpdate: true } };
const runOf = (threadId: string, ordinal: number) => `run:thread:${threadId}:ordinal:${ordinal}`;
const server = { createdBy: "agent", creationSource: "server" };
const live = { type: "live", providerSessionId: "session" };

/** The sessions of these threads end with their server. */
function* gone(w: Any, threadIds: ReadonlyArray<string>): Generator<Any, Any, Any> {
  const sessions = new Set<string>();
  for (const threadId of threadIds) {
    const { providerThreads } = yield* w.projection(threadId);
    for (const { providerSessionId } of providerThreads)
      if (providerSessionId !== null) sessions.add(providerSessionId);
  }
  for (const session of sessions) yield* w.session(session, null);
}

/** What the next server does before anybody can ask it for something. */
function* starts(w: Any): Generator<Any, Any, Any> {
  yield* w.recover("startup");
  yield* w.call("recoverDelegatedTasks");
  yield* w.call("resumeQueuedRuns");
}

function* crash(w: Any, ...threadIds: ReadonlyArray<string>): Generator<Any, Any, Any> {
  yield* gone(w, threadIds);
  yield* starts(w);
}

function* quit(w: Any, ...threadIds: ReadonlyArray<string>): Generator<Any, Any, Any> {
  yield* w.recover("prepare");
  yield* w.recover("shutdown");
  yield* gone(w, threadIds);
  yield* starts(w);
}

/** The message that the effect worker sends for a `provider-runtime.continue`. */
const continuation = (threadId: string, ordinal: number) =>
  message(threadId, `continues-${ordinal}`, {
    ...server,
    text: "Continue where you left off.",
    notification: { source: { kind: "system" }, outcome: "updated", summary: "Resumed" },
    restartContinuationOfRunId: runOf(threadId, ordinal),
  });

/** A run that says it is running although its provider never took the prompt. */
function* unaccepted(w: Any, threadId: string): Generator<Any, Any, Any> {
  const run = yield* w.run(threadId);
  const { attempts, nodes } = yield* w.projection(threadId);
  const now = w.now();
  const event = { threadId, runId: run.id, providerInstanceId: run.providerInstanceId };
  const runs = { status: "running", startedAt: now };
  const attempt = attempts.find(({ id }: Any) => id === run.activeAttemptId);
  const node = nodes.find(({ id }: Any) => id === run.rootNodeId);
  yield* w.write([
    { type: "run-attempt.updated", ...event, payload: { ...attempt, ...runs } },
    { type: "node.updated", ...event, nodeId: node.id, payload: { ...node, ...runs } },
    { type: "run.updated", ...event, payload: { ...run, ...runs } },
  ]);
}

function* waits(w: Any, threadId: string): Generator<Any, Any, Any> {
  const run = yield* w.run(threadId);
  const event = { threadId, runId: run.id, providerInstanceId: run.providerInstanceId };
  yield* w.write([{ type: "run.updated", ...event, payload: { ...run, status: "waiting" } }]);
}

const command = (id: string, fields: Any = {}) => ({
  id: `item:${id}`,
  status: "running",
  completedAt: null,
  input: `run ${id}`,
  nativeItemRef: { driver: "codex", nativeId: `native:${id}`, strength: "strong" },
  ...fields,
});

/** One thread each, which Node and Rust recover with the same writes. */
export const single: ReadonlyArray<Sequence> = [
  {
    name: "a crash cuts a running turn",
    from: "ProviderRuntimeRecoveryService: reconcileProjection",
    *run(w) {
      yield* working(w, "a");
      yield* item(w, "a", 1, "command_execution", command("shell"));
      yield* w.dispatch(queue("a", "queued"));
      yield* crash(w, "a");
      yield* w.recover("startup");
      yield* w.dispatch(message("a", "after"));
    },
  },
  {
    name: "a crash cuts a running turn that goes on",
    from: "ProviderRuntimeRecoveryService: restartContinuationRun",
    options: continues,
    *run(w) {
      yield* working(w, "a");
      yield* w.dispatch(queue("a", "queued"));
      yield* crash(w, "a");
      yield* w.runEffect("provider-runtime.continue");
      yield* w.dispatch(continuation("a", 1));
    },
  },
  {
    name: "a turn that crashes the server again and again",
    from: "ProviderRuntimeRecoveryService: processLossCount",
    options: continues,
    *run(w) {
      yield* working(w, "a");
      for (const ordinal of [1, 2, 3]) {
        yield* crash(w, "a");
        yield* w.runEffect("provider-runtime.continue");
        yield* w.dispatch(continuation("a", ordinal));
        yield* attached(w, "a", ordinal + 1);
        yield* running(w, "a", ordinal + 1);
      }
      yield* crash(w, "a");
    },
  },
  {
    name: "a server that quits in order goes on with its turn",
    from: "ProviderRuntimeRecoveryService: prepareForShutdown",
    options: continues,
    *run(w) {
      yield* working(w, "a");
      yield* w.dispatch(queue("a", "queued"));
      yield* quit(w, "a");
      yield* w.runEffect("provider-runtime.continue");
      yield* w.dispatch(continuation("a", 1));
    },
  },
  {
    name: "a server that quits in order without continuing",
    from: "ProviderRuntimeRecoveryService: prepareForShutdown",
    *run(w) {
      yield* working(w, "a");
      yield* quit(w, "a");
    },
  },
  {
    name: "the settings of a project decide whether its turn goes on",
    from: "ProviderRuntimeRecoveryService: prepareForShutdown",
    options: {
      settings: {
        projectSettingsOverrides: { p: { continueThreadsAfterServerUpdate: true } },
      },
    },
    *run(w) {
      yield* working(w, "a");
      yield* quit(w, "a");
    },
  },
  {
    name: "the settings of a project keep its turn cut",
    from: "ProviderRuntimeRecoveryService: prepareForShutdown",
    options: {
      settings: {
        continueThreadsAfterServerUpdate: true,
        projectSettingsOverrides: { p: { continueThreadsAfterServerUpdate: false } },
      },
    },
    *run(w) {
      yield* working(w, "a");
      yield* quit(w, "a");
    },
  },
  {
    name: "a user's prompt that never reached its provider is held",
    from: "ProviderRuntimeRecoveryService: recovers starting work after restart",
    options: continues,
    *run(w) {
      yield* started(w, "a");
      yield* w.dispatch(queue("a", "second"));
      yield* w.dispatch(queue("a", "third"));
      yield* crash(w, "a");
      yield* w.dispatch(on("a", "queue.resume"));
    },
  },
  {
    name: "a prompt whose provider never took it is held",
    from: "ProviderRuntimeRecoveryService: rewindUnacceptedRuns",
    *run(w) {
      yield* started(w, "a");
      yield* attached(w, "a");
      yield* unaccepted(w, "a");
      yield* crash(w, "a");
    },
  },
  {
    name: "a scheduled prompt is sent again until it crashes too often",
    from: "ProviderRuntimeRecoveryService: recovers starting-scheduled work after restart",
    options: continues,
    *run(w) {
      yield* w.project("p");
      yield* w.dispatch(create("a"));
      yield* w.dispatch(message("a", "scheduled", { ...server, scheduledTaskId: "task" }));
      yield* crash(w, "a");
      yield* w.runEffect("provider-turn.start", { error: "The provider ended." });
      yield* crash(w, "a");
    },
  },
  {
    name: "a scheduled prompt ends where threads do not go on",
    from: "ProviderRuntimeRecoveryService: unattendedRuns",
    *run(w) {
      yield* w.project("p");
      yield* w.dispatch(create("a"));
      yield* w.dispatch(message("a", "scheduled", { ...server, scheduledTaskId: "task" }));
      yield* crash(w, "a");
    },
  },
  {
    name: "a message whose worktree was still being made",
    from: "ProviderRuntimeRecoveryService: recovers preparing work after restart",
    options: continues,
    *run(w) {
      yield* w.project("p");
      yield* w.dispatch(create("a"));
      const workspaceStrategy = { type: "worktree", baseRef: "main" };
      const dispatchMode = { type: "defer_start", workspaceStrategy };
      yield* w.dispatch(message("a", "deferred", { dispatchMode }));
      yield* w.dispatch(queue("a", "queued"));
      yield* crash(w, "a");
    },
  },
  {
    name: "a waiting run keeps the checkpoint that can finish it",
    from: "ProviderRuntimeRecoveryService: preserves a replayable waiting run while cancelling its process-bound background work",
    options: continues,
    *run(w) {
      yield* working(w, "a");
      yield* waits(w, "a");
      yield* item(w, "a", 1, "command_execution", command("background"));
      yield* crash(w, "a");
    },
  },
  {
    name: "a question outlives its turn and an approval does not",
    from: "ProviderRuntimeRecoveryService: expires orphaned runtime requests before command readiness",
    options: continues,
    *run(w) {
      const run = yield* working(w, "a");
      yield* asked(w, "a", run, { id: "question", responds: live });
      yield* asked(w, "a", run, { id: "approval", kind: "command", responds: live });
      yield* asked(w, "a", run, { id: "message" });
      yield* crash(w, "a");
      yield* w.recover("startup");
    },
  },
  {
    name: "an approval ends when the server quits",
    from: "ProviderRuntimeRecoveryService: reconcileProjection",
    options: continues,
    *run(w) {
      const run = yield* working(w, "a");
      yield* asked(w, "a", run, { id: "approval", kind: "command", responds: live });
      yield* quit(w, "a");
    },
  },
  {
    name: "secrets, links, answers and steers of a turn that was cut",
    from: "ProviderRuntimeRecoveryService: recovery closes a secret card but leaves link and feedback cards and an unread steer open",
    options: continues,
    *run(w) {
      yield* working(w, "a");
      const open = { status: "waiting", completedAt: null };
      yield* item(w, "a", 1, "secret_request", {
        ...open,
        secretStatus: "pending",
        label: "GitHub token",
        reason: "Used as GH_TOKEN.",
      });
      yield* item(w, "a", 1, "link_request", {
        ...open,
        linkStatus: "pending",
        url: "https://box.example.ts.net",
        reason: "Run the suite there.",
      });
      yield* replied(w, "a", 1, "Half an ans");
      yield* w.dispatch(
        message("a", "steer", {
          dispatchMode: { type: "steer_active", targetRunId: runOf("a", 1) },
        }),
      );
      yield* crash(w, "a");
    },
  },
  {
    name: "an answer that was still being written",
    from: "ProviderRuntimeRecoveryService: reconcileProjection",
    *run(w) {
      const run = yield* working(w, "a");
      const now = w.now();
      const streaming = { messageId: "answer", text: "Half", streaming: true };
      yield* w.write([
        {
          type: "message.updated",
          threadId: "a",
          runId: run.id,
          nodeId: run.rootNodeId,
          payload: {
            createdBy: "agent",
            creationSource: "provider",
            id: "answer",
            threadId: "a",
            runId: run.id,
            nodeId: run.rootNodeId,
            role: "assistant",
            text: "Half",
            attachments: [],
            streaming: true,
            createdAt: now,
            updatedAt: now,
          },
        },
      ]);
      const open = { status: "running", completedAt: null };
      yield* item(w, "a", 1, "assistant_message", { ...open, ...streaming });
      yield* crash(w, "a");
    },
  },
  {
    name: "a provider's own agents end with their server",
    from: "ProviderRuntimeRecoveryService: endOrphanedNativeSubagent",
    options: continues,
    *run(w) {
      yield* working(w, "a", { modelSelection: claude });
      yield* nativeSubagent(w, "a", 1, "native");
      yield* providerThread(w, "a", 1, {
        pendingBackgroundTasks: [
          { taskId: "native:native", description: "The same agent" },
          { taskId: "watch", description: "Watch the build" },
        ],
      });
      yield* crash(w, "a");
      yield* w.runEffect("provider-runtime.continue");
      yield* w.dispatch(continuation("a", 1));
    },
  },
  {
    name: "work in the background of a finished turn",
    from: "ProviderRuntimeRecoveryService: records cancelled work on the provider thread that lost it after a provider switch",
    options: continues,
    *run(w) {
      yield* finished(w, "a", { modelSelection: claude });
      yield* item(w, "a", 1, "command_execution", command("server"));
      yield* providerThread(w, "a", 1, {
        pendingBackgroundTasks: [{ taskId: "build", description: "Watch the build" }],
      });
      yield* quit(w, "a");
    },
  },
  {
    name: "a stop that the crash overtook",
    from: "ProviderRuntimeRecoveryService: recovers running-delegated-stopped work after restart",
    options: continues,
    *run(w) {
      yield* working(w, "a");
      yield* w.dispatch(on("a", "thread.stop"));
      yield* crash(w, "a");
    },
  },
  {
    name: "a snoozed thread does not go on",
    from: "ProviderRuntimeRecoveryService: recovers running-delegated-snoozed work after restart",
    options: continues,
    *run(w) {
      yield* w.project("p");
      yield* w.dispatch(create("a"));
      yield* w.dispatch(message("a", "scheduled", { ...server, scheduledTaskId: "task" }));
      const { thread } = yield* w.projection("a");
      const snoozedUntil = "2026-05-02T00:00:00.000Z";
      const payload = { ...thread, snoozedUntil };
      yield* w.write([{ type: "thread.metadata-updated", threadId: "a", payload }]);
      yield* crash(w, "a");
    },
  },
  {
    name: "the member of a team waits for its team",
    from: "ProviderRuntimeRecoveryService: isTeamSession",
    options: continues,
    *run(w) {
      yield* working(w, "a");
      const { thread } = yield* w.projection("a");
      const payload = { ...thread, tags: ["agents-team-session"] };
      yield* w.write([{ type: "thread.metadata-updated", threadId: "a", payload }]);
      yield* quit(w, "a");
    },
  },
  {
    name: "a resume after a usage limit that was not sent",
    from: "ProviderRuntimeRecoveryService: recovers running-resume work after restart",
    options: continues,
    *run(w) {
      yield* working(w, "a");
      const resetAt = "2026-05-01T01:00:00.000Z";
      yield* failed(w, "a", 1, { resetAt });
      const limitRecovery = { runId: runOf("a", 1), resetAt, autoResume: true, snooze: false };
      yield* w.call("autoArmLimitRecovery", [{ commandId: "arm:a", threadId: "a", limitRecovery }]);
      w.advance(3_600_000);
      yield* w.dispatch(
        message("a", "resumes", {
          ...server,
          text: "Continue where you left off.",
          usageLimitContinuationOfRunId: runOf("a", 1),
          usageLimitRecoveryRequestId: "arm:a",
        }),
      );
      yield* crash(w, "a");
    },
  },
  {
    name: "a session that failed keeps its error",
    from: "ProviderRuntimeRecoveryService: extensionStatuses",
    *run(w) {
      yield* started(w, "a");
      yield* attached(w, "a", 1, {}, { status: "error", lastError: "It broke." });
      yield* running(w, "a");
      yield* crash(w, "a");
    },
  },
  {
    name: "nothing was lost",
    from: "ProviderRuntimeRecoveryService: reconcile",
    options: continues,
    *run(w) {
      yield* w.project("p");
      yield* w.dispatch(create("a"));
      yield* quit(w, "a");
      yield* working(w, "a-second");
      yield* ended(w, "a-second");
      yield* crash(w, "a-second");
    },
  },
];

/** Several threads in one pass, where Rust stops their sessions after them. */
export const several: ReadonlyArray<Sequence> = [
  {
    name: "a crash cuts two threads",
    from: "ProviderRuntimeRecoveryService: reconcile",
    options: continues,
    *run(w) {
      yield* working(w, "a");
      yield* w.dispatch(create("b", { modelSelection: claude }));
      yield* w.dispatch(message("b", "b-1"));
      yield* attached(w, "b");
      yield* running(w, "b");
      yield* gone(w, ["a", "b"]);
      yield* w.recover("startup");
    },
  },
  {
    name: "a server quits with a delegated task",
    from: "ProviderRuntimeRecoveryService: isAppOwnedDelegation",
    options: continues,
    *run(w) {
      yield* working(w, "a");
      const { child } = yield* delegated(w, "a", "task");
      yield* attached(w, child);
      yield* running(w, child);
      yield* w.recover("prepare");
      yield* w.recover("shutdown");
    },
  },
  {
    name: "a crash cuts a delegated task that had not started",
    from: "ProviderRuntimeRecoveryService: recovers running-delegated work after restart",
    options: continues,
    *run(w) {
      yield* working(w, "a");
      const { child } = yield* delegated(w, "a", "task");
      yield* gone(w, ["a", child]);
      yield* w.recover("startup");
    },
  },
];
