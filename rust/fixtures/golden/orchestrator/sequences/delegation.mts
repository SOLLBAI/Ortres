import type { Sequence } from "../recording.mts";
import {
  claude,
  codex,
  create,
  delegated,
  ended,
  finished,
  message,
  on,
  working,
} from "./helpers.mts";

const refused = { fails: "OrchestratorDispatchError" };
const always = { completionWake: "always" };

/** A task that runs in a linked environment. */
function* remote(w: any, id: string, fields = {}, fails?: string): Generator<any, any, any> {
  const run = yield* w.run("a");
  yield* w.dispatch(
    {
      type: "delegated_task.remote.request",
      commandId: `remote:${id}`,
      parentThreadId: "a",
      parentRunId: run.id,
      parentNodeId: run.rootNodeId,
      task: `Task ${id}`,
      driver: "codex",
      modelSelection: codex,
      remoteChild: { environmentId: "environment:far", threadId: `far:${id}`, label: "Far away" },
      ...fields,
    },
    fails === undefined ? {} : { fails },
  );
  const { subagents } = yield* w.projection("a");
  return subagents.find((candidate: any) => candidate.prompt === `Task ${id}`)?.id;
}

export const delegations: ReadonlyArray<Sequence> = [
  {
    name: "delegates tasks",
    from: "Orchestrator.control-reads: starts, finishes and follows up a task without reading the parent's history",
    *run(w) {
      yield* working(w, "a");
      yield* delegated(w, "a", "same");
      yield* delegated(w, "a", "claude", {
        ...always,
        title: "On Claude",
        modelSelection: claude,
        runtimeMode: "approval-required",
        interactionMode: "plan",
      });
      yield* delegated(w, "a", "worktree", {
        workspaceStrategy: { type: "worktree", baseRef: "main" },
        createdAt: "2026-05-01T00:00:01.000Z",
      });
      const run = yield* w.run("a");
      const request = (id: string, fields: any) => ({
        type: "delegated_task.request",
        createdBy: "agent",
        creationSource: "mcp",
        commandId: `task:${id}`,
        parentThreadId: "a",
        parentRunId: run.id,
        parentNodeId: run.rootNodeId,
        task: "Refused",
        modelSelection: codex,
        runtimeMode: "full-access",
        interactionMode: "default",
        ...fields,
      });
      yield* w.dispatch(request("node", { parentNodeId: "none" }), refused);
      yield* w.dispatch(request("run", { parentRunId: "none" }), refused);
      yield* w.dispatch(
        request("provider", { modelSelection: { instanceId: "none", model: "none" } }),
        { fails: "OrchestratorProviderAdapterError" },
      );
      yield* w.dispatch(on("a", "thread.stop"));
      yield* w.dispatch(request("stopping", {}), refused);
      yield* ended(w, "a", 1, "interrupted");
      yield* w.dispatch(request("ended", {}), refused);
    },
  },
  {
    name: "a task in a linked environment ends there",
    from: "RemoteDelegatedTask: wakes its parent with the result when it completes there",
    *run(w) {
      yield* working(w, "a");
      const taskId = yield* remote(w, "x", { ...always, title: "Far task" });
      yield* remote(w, "missing", { parentRunId: "none" }, refused.fails);
      const complete = (id: string, fields = {}) => ({
        type: "delegated_task.remote.complete",
        commandId: `complete:${id}`,
        parentThreadId: "a",
        taskId,
        status: "completed",
        result: "Done far away.",
        ...fields,
      });
      yield* w.dispatch(complete("missing", { taskId: "none" }), refused);
      yield* ended(w, "a");
      yield* w.dispatch(complete("x", { executedModel: "gpt-5.5", stoppedThere: "ran-out" }));
      yield* w.dispatch(complete("again"));
    },
  },
  {
    name: "a task in a linked environment is stopped",
    from: "RemoteDelegatedTask: keeps a newer stop recoverable after an older acknowledgement",
    *run(w) {
      yield* working(w, "a");
      const taskId = yield* remote(w, "x");
      const stop = (id: string) => ({
        type: "delegated_task.remote.stop",
        commandId: `stop:${id}`,
        parentThreadId: "a",
        taskId,
      });
      const complete = (id: string, fields = {}) => ({
        type: "delegated_task.remote.complete",
        commandId: `complete:${id}`,
        parentThreadId: "a",
        taskId,
        status: "completed",
        result: "Done.",
        ...fields,
      });
      yield* w.dispatch(stop("early"), refused);
      yield* w.dispatch(complete("x"));
      yield* w.dispatch(stop("first"));
      yield* w.dispatch(stop("second"));
      const stopped = { status: "interrupted", stoppedThere: "stopped" };
      yield* w.dispatch(complete("older", { ...stopped, stopCount: 1 }), refused);
      yield* w.dispatch(complete("newer", { ...stopped, stopCount: 2 }));
      yield* remote(w, "y");
      yield* w.dispatch(on("a", "thread.stop"));
      yield* remote(w, "stopping", {}, refused.fails);
    },
  },
  {
    name: "records a thread that an agent created",
    from: "Orchestrator.ts: thread.created.record",
    *run(w) {
      yield* finished(w, "a");
      yield* w.dispatch(create("b", { title: "Created" }));
      yield* w.dispatch(message("b", "b-1"));
      const run = yield* w.run("a");
      const target = yield* w.run("b");
      const record = (id: string, fields = {}) => ({
        type: "thread.created.record",
        commandId: `created:${id}`,
        parentThreadId: "a",
        parentRunId: run.id,
        parentNodeId: run.rootNodeId,
        targetThreadId: "b",
        targetRunId: target.id,
        ...fields,
      });
      yield* w.dispatch(record("b"));
      yield* w.dispatch(record("no-run", { targetRunId: null }));
      yield* w.dispatch(record("wrong-node", { parentNodeId: "none" }), refused);
      yield* w.dispatch(record("wrong-run", { targetRunId: run.id }), refused);
      yield* w.project("q");
      yield* w.dispatch(create("elsewhere", { projectId: "q" }));
      yield* w.dispatch(
        record("elsewhere", { targetThreadId: "elsewhere", targetRunId: null }),
        refused,
      );
    },
  },
  {
    name: "records the cards that ask for a secret or a link",
    from: "Orchestrator.control-reads: records a secret and a link card without reading the thread's history",
    *run(w) {
      const { id: runId, rootNodeId: nodeId } = yield* working(w, "a");
      const card = (type: string, id: string, turnItemId: string, fields: any) =>
        on("a", `${type}.record`, { runId, nodeId, turnItemId, reason: "Needed", ...fields }, id);
      const secret = (id: string, secretStatus: string, fields = {}) =>
        card("secret_request", id, "card:secret", { label: "Token", secretStatus, ...fields });
      yield* w.dispatch(
        secret("asks", "pending", {
          url: "https://example.com/token",
          placeholder: "tok_",
          delivery: "file",
          fields: [{ name: "email", label: "Email", secret: false }],
        }),
      );
      yield* w.dispatch(secret("saved", "saved"));
      yield* w.dispatch(secret("late", "declined"));
      const link = (id: string, linkStatus: string, fields = {}, turnItemId = "card:link") =>
        card("link_request", id, turnItemId, { linkStatus, ...fields });
      yield* w.dispatch(link("asks", "pending", { url: "https://far.example.com", label: "Far" }));
      yield* w.dispatch(link("other", "pending", { hint: "The laptop" }, "card:other"));
      yield* w.dispatch(link("another", "pending", {}, "card:third"));
      yield* w.dispatch(
        link("linked", "linked", {
          linkedEnvironmentId: "environment:far",
          linkedLabel: "Far away",
          wake: {
            messageId: "message:linked",
            text: "Linked.",
            notification: {
              source: { kind: "system" },
              outcome: "completed",
              summary: "Far away is linked",
            },
          },
        }),
      );
      yield* w.dispatch(link("failed", "failed", { failure: "No answer" }, "card:other"));
      yield* w.dispatch(
        card("secret_request", "no-run", "card:none", {
          runId: "none",
          label: "Token",
          secretStatus: "pending",
        }),
        refused,
      );
    },
  },
];
