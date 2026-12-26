import type { Sequence } from "../recording.mts";
import {
  attached,
  claude,
  codex,
  create,
  ended,
  failed,
  finished,
  item,
  message,
  on,
  providerThread,
  queue,
  running,
  started,
  working,
} from "./helpers.mts";

const refused = { fails: "OrchestratorDispatchError" };
const runOf = (threadId: string, ordinal: number) => `run:thread:${threadId}:ordinal:${ordinal}`;
const agent = { createdBy: "agent", creationSource: "mcp" };
const server = { createdBy: "agent", creationSource: "server" };
const byProvider = { createdBy: "agent", creationSource: "provider" };
const notice = (kind: string, fields = {}) => ({
  notification: { source: { kind, ...fields }, outcome: "updated", summary: "Something moved" },
});
const goal = { objective: "Finish the port", status: "active" };

/** A plan as the provider side stores it. */
function* planned(w: any, threadId: string, id: string, fields = {}): Generator<any, any, any> {
  const run = yield* w.run(threadId, 1);
  yield* w.write([
    {
      type: "plan.updated",
      threadId,
      runId: run.id,
      nodeId: run.rootNodeId,
      payload: {
        id,
        threadId,
        runId: run.id,
        nodeId: run.rootNodeId,
        status: "active",
        kind: "proposed_plan",
        markdown: "# Plan",
        ...fields,
      },
    },
  ]);
}

export const messages: ReadonlyArray<Sequence> = [
  {
    name: "reads what a sender intends against the run at hand",
    from: "runtimeLayer: resolves delivery intent against the active run and starts after it completes",
    *run(w) {
      yield* w.project("p");
      yield* w.dispatch(create("a"));
      yield* w.dispatch(message("a", "first", { deliveryIntent: "auto" }));
      yield* attached(w, "a");
      yield* running(w, "a");
      yield* w.dispatch(message("a", "now"));
      yield* w.dispatch(message("a", "mine", { ...agent, senderThreadId: "b" }));
      yield* w.dispatch(
        message("a", "mine-next", { ...agent, senderThreadId: "b", deliveryIntent: "auto" }),
      );
      yield* w.dispatch(
        message("a", "other", { ...agent, senderThreadId: "c", deliveryIntent: "auto" }),
      );
      yield* w.dispatch(on("a", "thread.stop"));
      yield* w.dispatch(message("a", "stopping", { deliveryIntent: "auto" }));
      yield* w.dispatch(message("a", "too-late", { deliveryIntent: "steer" }), refused);
      yield* w.dispatch(message("a", "restart", { deliveryIntent: "restart" }));
    },
  },
  {
    name: "a message for a run that ended starts the next one",
    from: "runtimeLayer: resolves delivery intent against the active run and starts after it completes",
    *run(w) {
      yield* finished(w, "a");
      const targetRunId = runOf("a", 1);
      yield* w.dispatch(
        message("a", "steer", { dispatchMode: { type: "steer_active", targetRunId } }),
      );
      yield* running(w, "a", 2);
      yield* ended(w, "a", 2, "interrupted");
      yield* w.dispatch(
        message("a", "restart", {
          dispatchMode: { type: "restart_active", targetRunId: runOf("a", 2) },
        }),
      );
      yield* running(w, "a", 3);
      yield* ended(w, "a", 3, "interrupted");
      yield* w.dispatch(
        message("a", "gone", {
          dispatchMode: { type: "steer_active", targetRunId: runOf("a", 3) },
        }),
        refused,
      );
      yield* w.dispatch(message("a", "intends", { deliveryIntent: "steer" }));
    },
  },
  {
    name: "a message wakes a snoozed thread unless it is automatic",
    from: "runtimeLayer: a %s message on a snoozed thread keeps the snooze only when automatic",
    *run(w) {
      yield* finished(w, "a");
      yield* w.dispatch(on("a", "thread.snooze", { snoozedUntil: "2026-05-02T00:00:00.000Z" }));
      yield* w.dispatch(queue("a", "notice", { ...server, ...notice("system") }));
      yield* running(w, "a", 2);
      yield* ended(w, "a", 2);
      yield* w.dispatch(message("a", "user", { creationSource: "mobile" }));
    },
  },
  {
    name: "keeps who sent a message",
    from: "runtimeLayer: keeps a linked environment's sender on started and queued messages",
    *run(w) {
      yield* w.project("p");
      yield* w.dispatch(create("a"));
      const linkedSender = { environmentId: "environment:far", threadId: "far", title: "Far away" };
      yield* w.dispatch(message("a", "started", { ...agent, linkedSender }));
      yield* w.dispatch(queue("a", "queued", { ...agent, linkedSender }));
      yield* w.dispatch(queue("a", "own", { ...agent, senderThreadId: "a" }));
      yield* w.dispatch(queue("a", "scheduled", { ...server, scheduledTaskId: "task" }));
      yield* w.dispatch(
        queue("a", "pinned", { ...server, scheduledTaskId: "task", modelSelection: claude }),
      );
    },
  },
  {
    name: "a queued message follows the model of the thread",
    from: "runtimeLayer: starts a queued agent message that names no model on a pick made while it waited",
    *run(w) {
      yield* working(w, "a");
      yield* w.dispatch(queue("a", "follows", agent));
      yield* w.dispatch(queue("a", "scheduled", { ...server, scheduledTaskId: "task" }));
      yield* w.dispatch(queue("a", "picks", { modelSelection: { ...codex, model: "gpt-5.5" } }));
      yield* w.dispatch(queue("a", "after-pick", agent));
      yield* w.dispatch(
        on("a", "thread.model-selection.set", { modelSelection: { ...codex, model: "gpt-5.6" } }),
      );
      for (const ordinal of [1, 2, 3, 4]) {
        yield* ended(w, "a", ordinal);
        yield* running(w, "a", ordinal + 1);
      }
    },
  },
  {
    name: "hands a thread to another provider and back",
    from: "Orchestrator.ts: provider.switch",
    *run(w) {
      yield* working(w, "a");
      yield* item(w, "a", 1, "assistant_message", {
        messageId: "message:answer",
        text: "The answer",
        streaming: false,
      });
      yield* ended(w, "a");
      yield* w.dispatch(message("a", "claude", { modelSelection: claude }));
      yield* attached(w, "a", 2);
      yield* running(w, "a", 2);
      yield* ended(w, "a", 2);
      yield* w.dispatch(message("a", "back", { modelSelection: codex }));
      yield* attached(w, "a", 3);
      yield* running(w, "a", 3);
      yield* ended(w, "a", 3);
      yield* w.dispatch(
        message("a", "account", { modelSelection: { ...codex, instanceId: "codex_alternate" } }),
      );
    },
  },
  {
    name: "a switch waits for work in the background",
    from: "Orchestrator.ts: Orchestrator.sessionHasBackgroundWork",
    *run(w) {
      yield* finished(w, "a", { modelSelection: claude });
      const { providerThreads } = yield* w.projection("a");
      const [{ id, providerSessionId }] = providerThreads;
      yield* w.session(providerSessionId, { instanceId: "claude", backgroundWork: [id] });
      yield* w.dispatch(message("a", "switches", { modelSelection: codex }), refused);
      yield* w.dispatch(message("a", "fresh", { freshContext: true }), refused);
      yield* w.dispatch(
        message("a", "scheduled", { ...server, scheduledTaskId: "task", freshContext: true }),
      );
    },
  },
  {
    name: "starts a fresh session",
    from: "runtimeLayer: starts a fresh scheduled delivery on a new provider thread after a provider switch",
    *run(w) {
      yield* finished(w, "a");
      yield* w.dispatch(message("a", "fresh", { freshContext: true }));
      yield* attached(w, "a", 2);
      yield* running(w, "a", 2);
      yield* w.dispatch(
        message("a", "next", {
          freshContext: true,
          dispatchMode: { type: "steer_active", targetRunId: runOf("a", 2) },
        }),
      );
      yield* ended(w, "a", 2);
      yield* running(w, "a", 3);
      yield* ended(w, "a", 3);
      yield* w.dispatch(message("a", "goes-on"));
    },
  },
  {
    name: "asks a turn for its result as data",
    from: "runtimeLayer: turns down a provider command asked for a result",
    *run(w) {
      yield* w.project("p");
      yield* w.dispatch(create("a"));
      const outputSchema = {
        type: "object",
        properties: { verdict: { type: "string" } },
        required: ["verdict"],
      };
      yield* w.dispatch(message("a", "command", { text: "/compact", outputSchema }), refused);
      yield* w.dispatch(
        message("a", "not-a-schema", { outputSchema: { $ref: "#/$defs/none" } }),
        refused,
      );
      yield* w.dispatch(message("a", "asks", { outputSchema }));
      yield* attached(w, "a");
      yield* running(w, "a");
      yield* w.dispatch(message("a", "never-joins", { outputSchema, deliveryIntent: "steer" }));
      yield* w.dispatch(on("a", "queued-run.cancel", { runId: runOf("a", 2) }));
      yield* ended(w, "a", 1, "interrupted");
      yield* w.dispatch(message("a", "resumes", { manualContinuationOfRunId: runOf("a", 1) }));
      yield* w.dispatch(
        on("a", "run.output.submit", { runId: runOf("a", 3), value: { verdict: "good" } }),
      );
    },
  },
  {
    name: "carries out a proposed plan",
    from: "Orchestrator.control-reads: implements a proposed plan that the command projection leaves out",
    *run(w) {
      yield* finished(w, "a");
      yield* planned(w, "a", "plan");
      yield* planned(w, "a", "steps", { kind: "todo_list", markdown: undefined, steps: [] });
      const sourcePlanRef = { threadId: "a", planId: "plan" };
      yield* w.dispatch(create("b"));
      yield* w.project("q");
      yield* w.dispatch(create("elsewhere", { projectId: "q" }));
      const missing = { threadId: "a", planId: "none" };
      yield* w.dispatch(message("b", "missing", { sourcePlanRef: missing }), refused);
      const steps = { threadId: "a", planId: "steps" };
      yield* w.dispatch(message("b", "steps", { sourcePlanRef: steps }), refused);
      yield* w.dispatch(message("elsewhere", "project", { sourcePlanRef }), refused);
      yield* w.dispatch(message("b", "implements", { sourcePlanRef }));
      yield* w.dispatch(message("b", "again", { sourcePlanRef }), refused);
      yield* planned(w, "a", "second");
      yield* w.dispatch(
        queue("b", "queued", { sourcePlanRef: { threadId: "a", planId: "second" } }),
      );
    },
  },
  {
    name: "continues a run that a restart cut",
    from: "runtimeLayer: admits restart continuations once and rejects a stale continuation behind newer work",
    *run(w) {
      yield* working(w, "a");
      yield* ended(w, "a", 1, "cancelled");
      const again = {
        ...server,
        ...notice("system"),
        text: "Continue where you left off.",
        restartContinuationOfRunId: runOf("a", 1),
      };
      yield* w.dispatch(message("a", "continues", again));
      yield* w.dispatch(message("a", "continues", again));
      yield* w.dispatch(message("a", "stale", again));
      yield* w.dispatch(queue("a", "queued"));
      yield* failed(w, "a", 2, { class: "provider_error", code: null, message: "Timed out" });
      yield* w.dispatch(
        message("a", "retries", { ...again, restartContinuationOfRunId: runOf("a", 2) }),
      );
      yield* w.dispatch(on("a", "thread.stop"));
      yield* w.dispatch(
        message("a", "stopped", { ...again, restartContinuationOfRunId: runOf("a", 4) }),
      );
    },
  },
  {
    name: "a user resumes an interrupted run once",
    from: "runtimeLayer: manually resumes an %s run ahead of its queued message only once",
    *run(w) {
      yield* working(w, "a");
      yield* w.dispatch(queue("a", "queued"));
      yield* w.dispatch(on("a", "thread.stop"));
      yield* ended(w, "a", 1, "interrupted");
      const resume = (id: string, fields = {}) =>
        message("a", id, { text: "", manualContinuationOfRunId: runOf("a", 1), ...fields });
      yield* w.dispatch(
        resume("not-now", { dispatchMode: { type: "queue_after_active" } }),
        refused,
      );
      yield* w.dispatch(resume("resumes"));
      yield* w.dispatch(resume("again"), refused);
    },
  },
  {
    name: "goes on when a usage limit resets",
    from: "runtimeLayer: guards a scheduled usage-limit continuation against %s",
    *run(w) {
      yield* working(w, "a");
      yield* w.dispatch(queue("a", "queued"));
      const resetAt = "2026-05-01T01:00:00.000Z";
      yield* failed(w, "a", 1, { resetAt });
      const runId = runOf("a", 1);
      const limitRecovery = { runId, resetAt, autoResume: true, snooze: true };
      yield* w.call("autoArmLimitRecovery", [{ commandId: "arm:a", threadId: "a", limitRecovery }]);
      const next = (id: string, fields = {}) =>
        message("a", id, {
          ...server,
          text: "Continue where you left off.",
          usageLimitContinuationOfRunId: runId,
          usageLimitRecoveryRequestId: "arm:a",
          dispatchMode: { type: "start_immediately" },
          ...fields,
        });
      yield* w.dispatch(next("early"));
      w.advance(3_600_000);
      yield* w.dispatch(next("another-request", { usageLimitRecoveryRequestId: "none" }));
      yield* w.dispatch(next("resumes", { usageLimitRecoveryRequestId: "send:early" }));
      yield* w.dispatch(next("again", { usageLimitRecoveryRequestId: "send:early" }));
    },
  },
  {
    name: "a goal goes first",
    from: "SteeringCompletion.integration: goal dispatch stops the active turn only with native support: %s",
    *run(w) {
      const antigravity = { instanceId: "antigravity", model: "gemini-3" };
      yield* working(w, "a", { modelSelection: antigravity });
      yield* w.dispatch(queue("a", "waits"));
      const send = (id: string, text: string, fields = {}) =>
        message("a", id, { text, deliveryIntent: "auto", ...fields });
      yield* w.dispatch(send("pause", "/goal pause"), refused);
      yield* w.dispatch(send("show", "/goal"), refused);
      yield* w.dispatch(queue("a", "only-queues", { text: "/goal Write the tests" }));
      yield* w.dispatch(send("set", "/goal Finish the port"));
      yield* ended(w, "a", 1, "interrupted");
    },
  },
  {
    name: "claude takes goals",
    from: "SteeringCompletion.integration: stops the running turn when a goal clear ends the goal driving it",
    *run(w) {
      yield* started(w, "a", { modelSelection: claude });
      yield* attached(w, "a");
      yield* w.dispatch(message("a", "early", { text: "/goal Ship it", deliveryIntent: "auto" }));
      yield* running(w, "a");
      yield* w.dispatch(message("a", "resume", { text: "/goal resume" }), refused);
      yield* w.dispatch(message("a", "clear", { text: "/goal clear", deliveryIntent: "auto" }));
      yield* w.dispatch(message("a", "other", { text: "/goal clear", modelSelection: codex }));
    },
  },
  {
    name: "compacts a thread",
    from: "Orchestrator.ts: Orchestrator.dispatchMessage",
    *run(w) {
      yield* w.project("p");
      yield* w.dispatch(create("a", { title: "/compact" }));
      const compact = (id: string, fields = {}) =>
        message("a", id, { text: "/compact", ...fields });
      yield* w.dispatch(compact("opens", { titleSeed: "/compact" }));
      yield* w.dispatch(queue("a", "titles", { titleSeed: "A real title" }));
      yield* attached(w, "a");
      yield* running(w, "a");
      yield* w.dispatch(message("a", "steers", { deliveryIntent: "steer" }));
      const idle = { ...server, idleCompaction: "beforeCacheExpires" };
      yield* w.dispatch(compact("busy", idle));
      yield* ended(w, "a", 1);
      yield* running(w, "a", 2);
      yield* ended(w, "a", 2);
      yield* w.dispatch(compact("idle", idle));
      yield* running(w, "a", 3);
      yield* ended(w, "a", 3);
      yield* w.dispatch(compact("returns", { idleCompaction: "onReturn" }));
      yield* w.dispatch(message("a", "waits", { deliveryIntent: "auto" }));
    },
  },
  {
    name: "a notice joins the goal it belongs to",
    from: "SteeringCompletion.integration: a $notice notice steers into the running turn: $steers (goal $goal)",
    *run(w) {
      yield* working(w, "a");
      const command = (id: string, fields = {}) =>
        queue("a", id, { ...server, ...notice("command", { commandId: "shell" }), ...fields });
      yield* w.dispatch(command("waits"));
      yield* providerThread(w, "a", 1, { goal });
      yield* w.dispatch(command("joins"));
      yield* w.dispatch(command("reads-like-a-command", { text: "/tmp was cleaned" }));
      yield* w.dispatch(command("from-the-provider", byProvider));
      yield* w.dispatch(command("not-a-notice", { createdBy: "user" }), refused);
      yield* w.dispatch(
        command("not-queued", { dispatchMode: { type: "start_immediately" } }),
        refused,
      );
    },
  },
  {
    name: "a provider's wake passes a held queue",
    from: "runtimeLayer: starts a provider wake queued beside a held queue",
    *run(w) {
      yield* working(w, "a");
      yield* w.dispatch(queue("a", "user"));
      yield* w.dispatch(on("a", "thread.stop"));
      yield* ended(w, "a", 1, "interrupted");
      const wake = (id: string) => queue("a", id, { ...byProvider, ...notice("task") });
      yield* w.dispatch(wake("starts"));
      yield* running(w, "a", 3);
      yield* w.dispatch(wake("queues"));
      yield* w.dispatch(queue("a", "agent", agent));
      yield* ended(w, "a", 3);
    },
  },
  {
    name: "a message after a failed worktree waits",
    from: "ThreadLaunchService: holds every message that arrives after the setup %s without a worktree",
    *run(w) {
      yield* w.project("p");
      yield* w.dispatch(create("a"));
      yield* w.dispatch(
        message("a", "1", {
          dispatchMode: {
            type: "defer_start",
            workspaceStrategy: { type: "worktree", baseRef: "main" },
          },
        }),
      );
      yield* w.dispatch(message("a", "joins", { deliveryIntent: "steer" }));
      yield* w.dispatch(
        on("a", "prepared-run.fail", {
          runId: runOf("a", 1),
          failure: { class: "provider_error", message: "No", code: null, retryable: null },
        }),
      );
      yield* w.dispatch(message("a", "waits"));
      yield* w.dispatch(queue("a", "agent", agent));
      yield* w.dispatch(on("a", "thread.metadata.update", { worktreePath: "/work/tree" }));
      yield* w.dispatch(message("a", "starts"));
    },
  },
  {
    name: "a provider's own thread takes no messages",
    from: "Orchestrator.ts: Orchestrator.appOwnedSubagentParentThreadId",
    *run(w) {
      yield* finished(w, "a");
      yield* w.dispatch(create("b"));
      const { thread } = yield* w.projection("b");
      yield* w.write([
        {
          type: "thread.metadata-updated",
          threadId: "b",
          payload: {
            ...thread,
            creationSource: "provider",
            lineage: { ...thread.lineage, parentThreadId: "a", relationshipToParent: "subagent" },
          },
        },
      ]);
      yield* w.dispatch(message("b", "refused"), {
        fails: "OrchestratorSubagentThreadReadOnlyError",
      });
    },
  },
  {
    name: "the first message to a thread nobody opened",
    from: "Orchestrator.control-reads: marks a never-visited thread's first completion unread",
    *run(w) {
      yield* w.project("p");
      yield* w.dispatch(create("a"));
      const { thread } = yield* w.projection("a");
      yield* w.write([
        {
          type: "thread.metadata-updated",
          threadId: "a",
          payload: { ...thread, lastVisitedAt: null, historyOrigin: "v1_import" },
        },
      ]);
      yield* w.dispatch(message("a", "compacts", { text: "/compact" }));
      yield* w.dispatch(message("a", "first"));
    },
  },
];
