import type { Sequence } from "../recording.mts";
import { claude, create, message, queue, started } from "./helpers.mts";

const supervised = { runtimeMode: "approval-required", interactionMode: "default" };
const setMode = (threadId: string, runtimeMode: string, id = runtimeMode) => ({
  type: "thread.runtime-mode.set",
  commandId: `mode:${threadId}:${id}`,
  threadId,
  runtimeMode,
});
const rename = (threadId: string, title = "After") => ({
  type: "thread.metadata.update",
  commandId: `rename:${threadId}`,
  threadId,
  title,
});
const ceiling = { maxRuntimeMode: "auto-accept-edits" };

/** A thread whose mode went above the ceiling before the policy arrived. */
function* raisedBehindPolicy(w: any, threadId: string): Generator<any, void, any> {
  const { thread } = yield* w.projection(threadId);
  yield* w.write([
    {
      type: "thread.runtime-mode-updated",
      threadId,
      payload: { ...thread, runtimeMode: "full-access" },
    },
  ]);
}

export const frame: ReadonlyArray<Sequence> = [
  {
    name: "creates a thread",
    from: "Orchestrator.receipt-race: commits a sidecar creation plan and replays its receipt without planning again",
    *run(w) {
      yield* w.project("p");
      yield* w.dispatch(create("a"));
      yield* w.dispatch(create("a"));
      yield* w.dispatch(create("a", { commandId: "create:again" }), {
        fails: "OrchestratorThreadAlreadyExistsError",
      });
      yield* w.dispatch(create("a", { commandId: "create:again" }), {
        fails: "OrchestratorCommandPreviouslyRejectedError",
      });
      yield* w.dispatch(create("b", { commandId: "create:a" }), {
        fails: "OrchestratorCommandIdConflictError",
      });
    },
  },
  {
    name: "creates threads with every optional field",
    from: "Orchestrator.ts: thread.create",
    *run(w) {
      yield* w.project("p");
      yield* w.dispatch(
        create("agent", {
          createdBy: "agent",
          creationSource: "mcp",
          branch: "feature/x",
          worktreePath: "/work/tree",
          interactionMode: "plan",
          runtimeMode: "approval-required",
          modelSelection: { ...claude, options: [{ id: "effort", value: "high" }] },
        }),
      );
      yield* w.dispatch(create("dated", { createdAt: "2026-04-01T00:00:00.000Z" }));
    },
  },
  {
    name: "starts a plain message",
    from: "runtimeLayer: resolves delivery intent against the active run and starts after it completes",
    *run(w) {
      yield* w.project("p");
      yield* w.dispatch(create("a"));
      yield* w.dispatch(message("a", "1"));
      yield* w.dispatch(message("a", "1"));
      yield* w.dispatch(create("b", { modelSelection: claude }));
      yield* w.dispatch(message("b", "2"));
    },
  },
  {
    name: "starts messages with a title seed, context and attachments",
    from: "Orchestrator.ts: Orchestrator.dispatchMessage",
    *run(w) {
      yield* w.project("p");
      yield* w.dispatch(create("a", { title: "New thread" }));
      yield* w.dispatch(message("a", "1", { titleSeed: "New thread" }));
      yield* w.dispatch(create("b"));
      yield* w.dispatch(
        message("b", "2", {
          titleSeed: "Another seed",
          attachments: [
            {
              type: "image",
              id: "attachment-1",
              name: "screen.png",
              mimeType: "image/png",
              sizeBytes: 12,
            },
          ],
          modelSelection: { instanceId: "codex", model: "gpt-5.5" },
        }),
      );
    },
  },
  {
    name: "sends to a snoozed and settled thread",
    from: "runtimeLayer: rejects settling a thread while a run is active",
    *run(w) {
      yield* w.project("p");
      yield* w.dispatch(create("a"));
      yield* w.dispatch({ type: "thread.settle", commandId: "settle", threadId: "a" });
      yield* w.dispatch(message("a", "1"));
      yield* w.dispatch(
        { ...rename("a"), expectedEmpty: true },
        {
          fails: "OrchestratorDispatchError",
        },
      );
      yield* w.dispatch(
        { type: "thread.settle", commandId: "settle:active", threadId: "a" },
        { fails: "OrchestratorDispatchError" },
      );
      yield* w.dispatch(create("b"));
      yield* w.dispatch({
        type: "thread.snooze",
        commandId: "snooze",
        threadId: "b",
        snoozedUntil: "2026-05-02T00:00:00.000Z",
      });
      yield* w.dispatch(message("b", "2"));
    },
  },
  {
    name: "visits a thread",
    from: "runtimeLayer: applies lifecycle commands idempotently and emits archive/removal shell deltas",
    *run(w) {
      yield* w.project("p");
      yield* w.dispatch(create("a"));
      const visit = (id: string, visitedAt: string) => ({
        type: "thread.visit",
        commandId: `visit:${id}`,
        threadId: "a",
        visitedAt,
      });
      yield* w.dispatch(visit("1", "2026-05-01T00:01:00.000Z"));
      yield* w.dispatch(visit("older", "2026-05-01T00:00:30.000Z"));
      yield* w.dispatch(visit("2", "2026-05-01T00:02:00.000Z"));
      yield* w.dispatch(
        { ...visit("missing", "2026-05-01T00:02:00.000Z"), threadId: "missing" },
        { fails: "OrchestratorProjectionError" },
      );
    },
  },
  {
    name: "keeps a rejected command rejected",
    from: "runtimeLayer: persists rejected command receipts across retries",
    *run(w) {
      const archive = { type: "thread.archive", commandId: "archive", threadId: "missing" };
      yield* w.dispatch(archive, { fails: "OrchestratorProjectionError" });
      yield* w.dispatch(archive, { fails: "OrchestratorCommandPreviouslyRejectedError" });
    },
  },
  {
    name: "refuses a limited command on a raised thread",
    from: "DispatchModeLimit: refuses a limited command on a thread its user raised, and records nothing",
    *run(w) {
      yield* w.project("p");
      yield* w.dispatch(create("a", supervised));
      yield* w.dispatch(setMode("a", "full-access"));
      yield* w.dispatch(rename("a"), {
        limit: supervised,
        fails: "OrchestratorThreadAboveModeLimitError",
      });
      yield* w.dispatch(setMode("a", "approval-required"));
      yield* w.dispatch(rename("a"), { limit: supervised });
      yield* w.dispatch(
        {
          type: "thread.interaction-mode.set",
          commandId: "plan",
          threadId: "a",
          interactionMode: "default",
        },
        {
          limit: { runtimeMode: "full-access", interactionMode: "plan" },
          fails: "OrchestratorThreadAboveModeLimitError",
        },
      );
    },
  },
  {
    name: "refuses to fork a raised thread",
    from: "DispatchModeLimit: refuses to fork a source thread its user raised",
    *run(w) {
      yield* w.project("p");
      yield* w.dispatch(create("a", supervised));
      yield* w.dispatch(setMode("a", "full-access"));
      const fork = {
        type: "thread.fork",
        commandId: "fork",
        sourceThreadId: "a",
        targetThreadId: "b",
        sourcePoint: { type: "latest_stable" },
        createdBy: "agent",
        creationSource: "mcp",
      };
      yield* w.dispatch(fork, {
        limit: supervised,
        fails: "OrchestratorThreadAboveModeLimitError",
      });
      yield* w.dispatch(setMode("a", "approval-required"));
      yield* w.dispatch(fork, { limit: supervised, fails: "OrchestratorDispatchError" });
    },
  },
  {
    name: "refuses modes above the ceiling",
    from: "DispatchModeLimit: refuses the user's own thread and mode changes above the ceiling",
    options: ceiling,
    *run(w) {
      yield* w.project("p");
      yield* w.dispatch(create("a", { commandId: "create:full" }), {
        fails: "OrchestratorRuntimeModeAboveCeilingError",
      });
      yield* w.dispatch(create("a", supervised));
      yield* w.dispatch(setMode("a", "auto"), {
        fails: "OrchestratorRuntimeModeAboveCeilingError",
      });
      yield* w.dispatch(setMode("a", "auto-accept-edits"));
    },
  },
  {
    name: "narrows a caller's limit to the ceiling",
    from: "DispatchModeLimit: narrows an MCP caller's limit to the ceiling inside the lock",
    options: ceiling,
    *run(w) {
      const limit = { runtimeMode: "full-access", interactionMode: "default" };
      yield* w.project("p");
      yield* w.dispatch(create("a", supervised));
      yield* w.dispatch(setMode("a", "full-access"), {
        limit,
        fails: "OrchestratorRuntimeModeAboveCeilingError",
      });
      yield* raisedBehindPolicy(w, "a");
      yield* w.dispatch(rename("a"), { limit, fails: "OrchestratorThreadAboveModeLimitError" });
    },
  },
  {
    name: "refuses turns above the ceiling",
    from: "DispatchModeLimit: refuses turns on a thread above the ceiling until its mode is lowered",
    options: ceiling,
    *run(w) {
      yield* w.project("p");
      yield* w.dispatch(create("a", supervised));
      yield* raisedBehindPolicy(w, "a");
      yield* w.dispatch(message("a", "1"), { fails: "OrchestratorRuntimeModeAboveCeilingError" });
      yield* w.dispatch(rename("a"));
      yield* w.dispatch(setMode("a", "approval-required"));
      yield* w.dispatch(message("a", "1"));
    },
  },
  {
    name: "starts a queue once the mode is lowered",
    from: "DispatchModeLimit: starts a queue that waited above the ceiling once the mode is lowered",
    options: ceiling,
    *run(w) {
      const running = yield* started(w, "a", supervised);
      yield* w.dispatch(queue("a", "waiting"));
      const { thread } = yield* w.projection("a");
      yield* w.write([
        {
          type: "thread.runtime-mode-updated",
          threadId: "a",
          payload: { ...thread, runtimeMode: "full-access" },
        },
        {
          type: "run.updated",
          threadId: "a",
          runId: running.id,
          providerInstanceId: running.providerInstanceId,
          payload: { ...running, status: "completed" },
        },
      ]);
      yield* w.dispatch(setMode("a", "approval-required"));
    },
  },
];
