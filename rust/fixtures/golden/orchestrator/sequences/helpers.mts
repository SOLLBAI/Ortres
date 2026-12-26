// Commands and provider events that many sequences share.
import { providers } from "../world.mts";

type Any = any;

export const codex = { instanceId: "codex", model: "gpt-5.4" };
export const claude = { instanceId: "claude", model: "claude-sonnet-5" };
const user = { createdBy: "user", creationSource: "web" } as const;

export const create = (threadId: string, fields: Any = {}) => ({
  type: "thread.create",
  ...user,
  commandId: `create:${threadId}`,
  threadId,
  projectId: "p",
  title: `Thread ${threadId}`,
  modelSelection: codex,
  runtimeMode: "full-access",
  interactionMode: "default",
  branch: null,
  worktreePath: null,
  ...fields,
});

export const message = (threadId: string, id: string, fields: Any = {}) => ({
  type: "message.dispatch",
  ...user,
  commandId: `send:${id}`,
  threadId,
  messageId: `message:${id}`,
  text: `Text of ${id}`,
  attachments: [],
  dispatchMode: { type: "start_immediately" },
  ...fields,
});

export const queue = (threadId: string, id: string, fields: Any = {}) =>
  message(threadId, id, { dispatchMode: { type: "queue_after_active" }, ...fields });

/** Any other command of a thread. `id` tells two of the same type apart. */
export const on = (threadId: string, type: string, fields: Any = {}, id = "") => ({
  type,
  commandId: `${type}:${threadId}${id && `:${id}`}`,
  threadId,
  ...fields,
});

const provider = (instanceId: string) =>
  providers.find((candidate) => candidate.instanceId === instanceId)!;

/**
 * Attaches the provider session a run waits for, and makes it alive. `state` is what the live
 * session answers beyond its capabilities.
 */
export function* attached(
  w: Any,
  threadId: string,
  ordinal = 1,
  state: Any = {},
  fields: Any = {},
): Generator<Any, Any, Any> {
  const run = yield* w.run(threadId, ordinal);
  const projection = yield* w.projection(threadId);
  const { providerSessionId } = projection.providerThreads.find(
    (candidate: Any) => candidate.id === run.providerThreadId,
  );
  const { driver, capabilities } = provider(run.providerInstanceId);
  const now = w.now();
  yield* w.write([
    {
      type: "provider-session.attached",
      threadId,
      driver,
      providerInstanceId: run.providerInstanceId,
      payload: {
        id: providerSessionId,
        driver,
        providerInstanceId: run.providerInstanceId,
        status: "running",
        cwd: "/work/p",
        model: run.modelSelection.model,
        capabilities,
        createdAt: now,
        updatedAt: now,
        lastError: null,
        ...fields,
      },
    },
  ]);
  if (state !== null)
    yield* w.session(providerSessionId, { instanceId: run.providerInstanceId, ...state });
  return providerSessionId;
}

/** What the provider side stores once the turn of a started run is running. */
export function* running(w: Any, threadId: string, ordinal = 1): Generator<Any, Any, Any> {
  const run = yield* w.run(threadId, ordinal);
  const projection = yield* w.projection(threadId);
  const providerThread = projection.providerThreads.find(
    (candidate: Any) => candidate.id === run.providerThreadId,
  );
  const { driver } = providerThread;
  const now = w.now();
  const event = { threadId, runId: run.id, driver, providerInstanceId: run.providerInstanceId };
  const turnId = `turn:${threadId}:${ordinal}`;
  const attempt = projection.attempts.find(
    (candidate: Any) => candidate.id === run.activeAttemptId,
  );
  const node = projection.nodes.find((candidate: Any) => candidate.id === run.rootNodeId);
  yield* w.write([
    {
      type: "provider-thread.updated",
      ...event,
      payload: {
        ...providerThread,
        nativeThreadRef: providerThread.nativeThreadRef ?? {
          driver,
          nativeId: `native:${threadId}`,
          strength: "strong",
        },
        status: "active",
        updatedAt: now,
      },
    },
    {
      type: "provider-turn.updated",
      ...event,
      payload: {
        id: turnId,
        providerThreadId: providerThread.id,
        nodeId: run.rootNodeId,
        runAttemptId: run.activeAttemptId,
        nativeTurnRef: { driver, nativeId: turnId, strength: "strong" },
        ordinal,
        status: "running",
        startedAt: now,
        completedAt: null,
      },
    },
    {
      type: "run-attempt.updated",
      ...event,
      payload: { ...attempt, providerTurnId: turnId, status: "running", startedAt: now },
    },
    {
      type: "node.updated",
      ...event,
      nodeId: node.id,
      payload: { ...node, providerTurnId: turnId, status: "running", startedAt: now },
    },
    { type: "run.updated", ...event, payload: { ...run, status: "running", startedAt: now } },
  ]);
  return yield* w.run(threadId, ordinal);
}

const turnOf = (projection: Any, run: Any) =>
  projection.providerTurns.find((turn: Any) => turn.runAttemptId === run.activeAttemptId);

/** The end of a run as run finalization stores it. */
export function* ended(
  w: Any,
  threadId: string,
  ordinal = 1,
  status = "completed",
  fields: Any = {},
): Generator<Any, Any, Any> {
  const run = yield* w.run(threadId, ordinal);
  const projection = yield* w.projection(threadId);
  const now = w.now();
  const turn = turnOf(projection, run);
  const attempt = projection.attempts.find(
    (candidate: Any) => candidate.id === run.activeAttemptId,
  );
  const node = projection.nodes.find((candidate: Any) => candidate.id === run.rootNodeId);
  const event = { threadId, runId: run.id, providerInstanceId: run.providerInstanceId };
  const end = { status, completedAt: now };
  const checkpointId = `checkpoint:${threadId}:${ordinal}`;
  const scope = projection.checkpointScopes.find((candidate: Any) => candidate.runId === run.id);
  const captured = status === "completed" && scope !== undefined;
  yield* w.write([
    ...(captured
      ? [
          {
            type: "checkpoint.captured",
            ...event,
            nodeId: node.id,
            payload: {
              id: checkpointId,
              threadId,
              scopeId: scope.id,
              runId: run.id,
              nodeId: node.id,
              parentCheckpointId: null,
              ordinalWithinScope: ordinal,
              appRunOrdinal: ordinal,
              ref: `refs/checkpoints/${threadId}/${ordinal}`,
              status: "ready",
              files: [],
              capturedAt: now,
            },
          },
        ]
      : []),
    ...(turn === undefined
      ? []
      : [{ type: "provider-turn.updated", ...event, payload: { ...turn, ...end } }]),
    { type: "run-attempt.updated", ...event, payload: { ...attempt, ...end } },
    { type: "node.updated", ...event, nodeId: node.id, payload: { ...node, ...end } },
    {
      type: "run.updated",
      ...event,
      payload: { ...run, ...end, ...(captured && { checkpointId }), ...fields },
    },
  ]);
  return yield* w.run(threadId, ordinal);
}

/** A provider failure on a run, as the turn item its reader looks for. */
export function* failed(
  w: Any,
  threadId: string,
  ordinal = 1,
  failure: Any = {},
): Generator<Any, Any, Any> {
  const run = yield* w.run(threadId, ordinal);
  yield* item(w, threadId, ordinal, "error", {
    status: "failed",
    failure: {
      class: "usage_limit",
      message: "Usage limit reached",
      code: "usage_limit",
      retryable: null,
      ...failure,
    },
  });
  return yield* ended(w, threadId, run.ordinal, "failed");
}

/** Stores a turn item of a run. */
export function* item(
  w: Any,
  threadId: string,
  ordinal: number,
  type: string,
  fields: Any,
): Generator<Any, Any, Any> {
  const run = yield* w.run(threadId, ordinal);
  const now = w.now();
  const payload = {
    id: `item:${threadId}:${type}`,
    type,
    threadId,
    runId: run.id,
    nodeId: run.rootNodeId,
    providerThreadId: run.providerThreadId,
    providerTurnId: null,
    nativeItemRef: null,
    parentItemId: null,
    ordinal: ordinal * 1_000_000 + 2,
    status: "completed",
    title: null,
    startedAt: now,
    completedAt: now,
    updatedAt: now,
    ...fields,
  };
  yield* w.write([
    {
      type: "turn-item.updated",
      threadId,
      runId: run.id,
      nodeId: payload.nodeId,
      providerInstanceId: run.providerInstanceId,
      payload,
    },
  ]);
  return payload;
}

/** A task of the provider's own, as its record and its item. */
export function* nativeSubagent(
  w: Any,
  threadId: string,
  ordinal: number,
  id: string,
  fields: Any = {},
): Generator<Any, Any, Any> {
  const run = yield* w.run(threadId, ordinal);
  const now = w.now();
  const { driver } = provider(run.providerInstanceId);
  const shared = {
    origin: "provider_native",
    driver,
    providerInstanceId: run.providerInstanceId,
    childThreadId: null,
    prompt: `Prompt of ${id}`,
    result: null,
    status: "running",
    title: null,
    startedAt: now,
    completedAt: null,
    updatedAt: now,
    ...fields,
  };
  const task = {
    id,
    threadId,
    runId: run.id,
    parentNodeId: run.rootNodeId,
    createdBy: "agent",
    providerThreadId: null,
    nativeTaskRef: { driver, nativeId: `native:${id}`, strength: "strong" },
    model: null,
    ...shared,
  };
  const event = { threadId, runId: run.id, nodeId: id };
  yield* w.write([
    { type: "subagent.updated", ...event, payload: task },
    {
      type: "node.updated",
      ...event,
      payload: {
        id,
        threadId,
        runId: run.id,
        parentNodeId: run.rootNodeId,
        rootNodeId: run.rootNodeId,
        kind: "subagent",
        status: shared.status,
        countsForRun: false,
        providerThreadId: null,
        providerTurnId: null,
        nativeItemRef: null,
        runtimeRequestId: null,
        checkpointScopeId: null,
        startedAt: now,
        completedAt: null,
      },
    },
    {
      type: "turn-item.updated",
      ...event,
      payload: {
        id: `item:${id}`,
        type: "subagent",
        threadId,
        runId: run.id,
        nodeId: id,
        providerThreadId: run.providerThreadId,
        providerTurnId: `turn:${threadId}:${ordinal}`,
        nativeItemRef: null,
        parentItemId: null,
        ordinal: ordinal * 1_000_000 + 4,
        subagentId: id,
        ...shared,
      },
    },
  ]);
  return task;
}

/** Stores the provider thread of a run with these fields changed. */
export function* providerThread(
  w: Any,
  threadId: string,
  ordinal: number,
  fields: Any,
): Generator<Any, Any, Any> {
  const run = yield* w.run(threadId, ordinal);
  const { providerThreads } = yield* w.projection(threadId);
  const current = providerThreads.find((candidate: Any) => candidate.id === run.providerThreadId);
  const payload = { ...current, ...fields };
  yield* w.write([{ type: "provider-thread.updated", threadId, payload }]);
  return payload;
}

/** A question or approval that waits for the user. `run` is null when no run waits with it. */
export function* asked(
  w: Any,
  threadId: string,
  run: Any = null,
  { id = "request", kind = "user_input", responds = { type: "message" } as Any } = {},
): Generator<Any, Any, Any> {
  const now = w.now();
  const requestId = `${id}:${threadId}`;
  const nodeId = `node:${requestId}`;
  const turn = run === null ? undefined : turnOf(yield* w.projection(threadId), run);
  const event = { threadId, nodeId, ...(run === null ? {} : { runId: run.id }) };
  const question = kind === "user_input";
  yield* w.write([
    {
      type: "node.updated",
      ...event,
      payload: {
        id: nodeId,
        threadId,
        runId: run?.id ?? null,
        parentNodeId: run?.rootNodeId ?? null,
        rootNodeId: run?.rootNodeId ?? nodeId,
        kind: question ? "user_input_request" : "approval_request",
        status: "waiting",
        countsForRun: false,
        providerThreadId: run?.providerThreadId ?? null,
        providerTurnId: turn?.id ?? null,
        nativeItemRef: null,
        runtimeRequestId: requestId,
        checkpointScopeId: null,
        startedAt: now,
        completedAt: null,
      },
    },
    {
      type: "runtime-request.updated",
      ...event,
      payload: {
        id: requestId,
        nodeId,
        providerTurnId: turn?.id ?? null,
        nativeRequestRef: null,
        kind,
        status: "pending",
        responseCapability: responds,
        createdAt: now,
        resolvedAt: null,
      },
    },
    {
      type: "turn-item.updated",
      ...event,
      payload: {
        id: `item:${requestId}`,
        type: question ? "user_input_request" : "approval_request",
        threadId,
        runId: run?.id ?? null,
        nodeId,
        providerThreadId: run?.providerThreadId ?? null,
        providerTurnId: turn?.id ?? null,
        nativeItemRef: null,
        parentItemId: null,
        ordinal: (run?.ordinal ?? 0) * 1_000_000 + 3,
        status: "waiting",
        title: null,
        startedAt: now,
        completedAt: null,
        updatedAt: now,
        requestId,
        ...(question
          ? {
              ...(responds.type === "message" && { responseMode: "message" }),
              questions: [{ id: "choice", header: "Choice", question: "Continue?", options: [] }],
            }
          : { requestKind: kind, prompt: "Run it?" }),
      },
    },
  ]);
  return requestId;
}

/** A thread in project `p` whose first message has started a run. */
export function* started(w: Any, threadId: string, fields: Any = {}): Generator<Any, Any, Any> {
  yield* w.project("p");
  yield* w.dispatch(create(threadId, fields));
  yield* w.dispatch(message(threadId, `${threadId}-1`));
  return yield* w.run(threadId);
}

/** The same, once the provider works on it. */
export function* working(w: Any, threadId: string, fields: Any = {}): Generator<Any, Any, Any> {
  yield* started(w, threadId, fields);
  yield* attached(w, threadId);
  return yield* running(w, threadId);
}

/** The same, once its first run is complete. */
export function* finished(w: Any, threadId: string, fields: Any = {}): Generator<Any, Any, Any> {
  yield* working(w, threadId, fields);
  return yield* ended(w, threadId);
}

/** Delegates a task from a run of `threadId`. Returns the task's id and its thread's. */
export function* delegated(
  w: Any,
  threadId: string,
  id: string,
  fields: Any = {},
  ordinal = 1,
): Generator<Any, Any, Any> {
  const run = yield* w.run(threadId, ordinal);
  yield* w.dispatch({
    type: "delegated_task.request",
    createdBy: "agent",
    creationSource: "mcp",
    commandId: `task:${id}`,
    parentThreadId: threadId,
    parentRunId: run.id,
    parentNodeId: run.rootNodeId,
    task: `Task ${id}`,
    modelSelection: codex,
    runtimeMode: "full-access",
    interactionMode: "default",
    ...fields,
  });
  const { subagents } = yield* w.projection(threadId);
  const task = subagents.find((candidate: Any) => candidate.prompt === `Task ${id}`);
  return { taskId: task.id, child: task.childThreadId };
}

/** Stores what the agent answered in a run. */
export function* replied(
  w: Any,
  threadId: string,
  ordinal = 1,
  text = "Done.",
): Generator<Any, Any, Any> {
  const run = yield* w.run(threadId, ordinal);
  const now = w.now();
  const messageId = `answer:${threadId}:${ordinal}`;
  yield* w.write([
    {
      type: "message.updated",
      threadId,
      runId: run.id,
      nodeId: run.rootNodeId,
      payload: {
        createdBy: "agent",
        creationSource: "provider",
        id: messageId,
        threadId,
        runId: run.id,
        nodeId: run.rootNodeId,
        role: "assistant",
        text,
        attachments: [],
        streaming: false,
        createdAt: now,
        updatedAt: now,
      },
    },
  ]);
  yield* item(w, threadId, ordinal, "assistant_message", { messageId, text, streaming: false });
}

/** The same as `finished` for a run that has started: its session, its answer and its end. */
export function* answers(
  w: Any,
  threadId: string,
  ordinal = 1,
  status = "completed",
): Generator<Any, Any, Any> {
  yield* attached(w, threadId, ordinal);
  yield* running(w, threadId, ordinal);
  yield* replied(w, threadId, ordinal);
  return yield* ended(w, threadId, ordinal, status);
}
