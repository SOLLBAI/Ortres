import {
  type OrchestrationV2DomainEvent,
  type OrchestrationV2Run,
  type OrchestrationV2ThreadProjection,
  type OrchestrationV2TurnItem,
} from "@ortres/contracts";

/**
 * The part of a thread a team watcher needs: run status, the answer text, and the tool calls of
 * the runs that can still answer. It is accumulated from the stream before the live window trims
 * the projection, so watching a member never needs its whole transcript.
 */
export interface ThreadRunDetails {
  readonly runs: ReadonlyArray<
    Pick<
      OrchestrationV2Run,
      "id" | "userMessageId" | "ordinal" | "status" | "startedAt" | "queueHeld"
    >
  >;
  readonly messages: ReadonlyArray<{
    readonly id: string;
    readonly runId: string | null;
    readonly role: string;
    readonly text: string;
    readonly streaming: boolean;
  }>;
  readonly turnItems: ReadonlyArray<{
    readonly id: string;
    readonly ordinal: number;
    readonly runId: string | null;
    readonly type: string;
    readonly status: string;
    readonly toolName?: string | null;
    readonly input?: unknown;
    readonly output?: unknown;
    readonly title?: string | null;
    readonly failure?: unknown;
  }>;
  readonly thread: {
    readonly worktreePath: string | null;
    readonly branch: string | null;
  };
}

export const EMPTY_THREAD_RUN_DETAILS: ThreadRunDetails = {
  runs: [],
  messages: [],
  turnItems: [],
  thread: { worktreePath: null, branch: null },
};

const ACTIVE_RUN_STATUSES: ReadonlySet<OrchestrationV2Run["status"]> = new Set([
  "preparing",
  "queued",
  "starting",
  "running",
  "waiting",
]);

// A failed run's watcher stays mounted for a late answer, so its details must outlive the
// latest-three window. Completed runs settle their watcher and need no such retention.
const WATCHED_TERMINAL_STATUSES: ReadonlySet<OrchestrationV2Run["status"]> = new Set([
  "failed",
  "interrupted",
  "cancelled",
  "rolled_back",
]);

const RESTART_CONTINUATION_PREFIX = "message:restart-continuation:";

function observedRunIds(runs: ThreadRunDetails["runs"]): ReadonlySet<string> {
  const ids = new Set<string>();
  for (const run of runs) {
    if (ACTIVE_RUN_STATUSES.has(run.status) || WATCHED_TERMINAL_STATUSES.has(run.status)) {
      ids.add(String(run.id));
    }
  }
  // The latest run keeps its answer available after it settles; a few before it cover a
  // continuation chain and a watcher that is about to settle.
  for (const run of [...runs].sort((left, right) => left.ordinal - right.ordinal).slice(-3)) {
    ids.add(String(run.id));
  }
  let grew = true;
  while (grew) {
    grew = false;
    for (const run of runs) {
      if (!ids.has(String(run.id))) continue;
      if (!run.userMessageId.startsWith(RESTART_CONTINUATION_PREFIX)) continue;
      const original = run.userMessageId.slice(RESTART_CONTINUATION_PREFIX.length);
      if (runs.some((candidate) => String(candidate.id) === original) && !ids.has(original)) {
        ids.add(original);
        grew = true;
      }
    }
  }
  return ids;
}

function compactTurnItem(item: OrchestrationV2TurnItem): ThreadRunDetails["turnItems"][number] {
  return {
    id: String(item.id),
    ordinal: item.ordinal,
    runId: item.runId === null ? null : String(item.runId),
    type: item.type,
    status: item.status,
    ...(item.type === "dynamic_tool" ? { toolName: item.toolName } : {}),
    ...(item.type === "dynamic_tool" ? { input: item.input, output: item.output } : {}),
    ...(item.type === "command_execution" ? { title: item.title } : {}),
    ...(item.type === "error" ? { failure: item.failure } : {}),
  };
}

function compactMessage(
  message: OrchestrationV2ThreadProjection["messages"][number],
): ThreadRunDetails["messages"][number] {
  return {
    id: String(message.id),
    runId: message.runId === null ? null : String(message.runId),
    role: message.role,
    text: message.text,
    streaming: message.streaming,
  };
}

function runsOf(projection: OrchestrationV2ThreadProjection): ThreadRunDetails["runs"] {
  return projection.runs.map((run) => ({
    id: run.id,
    userMessageId: run.userMessageId,
    ordinal: run.ordinal,
    status: run.status,
    startedAt: run.startedAt,
    ...(run.queueHeld === undefined ? {} : { queueHeld: run.queueHeld }),
  }));
}

function threadOf(projection: OrchestrationV2ThreadProjection): ThreadRunDetails["thread"] {
  return {
    worktreePath: projection.thread.worktreePath ?? null,
    branch: projection.thread.branch ?? null,
  };
}

function retainObservedRuns(
  details: ThreadRunDetails,
  runs: ThreadRunDetails["runs"],
): ThreadRunDetails {
  const observed = observedRunIds(runs);
  const messages = details.messages.filter(
    (message) => message.runId !== null && observed.has(message.runId),
  );
  const turnItems = details.turnItems.filter(
    (item) => item.runId !== null && observed.has(item.runId),
  );
  if (
    details.runs === runs &&
    messages.length === details.messages.length &&
    turnItems.length === details.turnItems.length
  ) {
    return details;
  }
  return { ...details, runs, messages, turnItems };
}

export function threadRunDetailsFromProjection(
  projection: OrchestrationV2ThreadProjection,
): ThreadRunDetails {
  const runs = runsOf(projection);
  const observed = observedRunIds(runs);
  return {
    runs,
    messages: projection.messages
      .filter(
        (message) =>
          message.role === "assistant" &&
          message.runId !== null &&
          observed.has(String(message.runId)),
      )
      .map(compactMessage),
    turnItems: projection.turnItems
      .filter((item) => item.runId !== null && observed.has(String(item.runId)))
      .map(compactTurnItem),
    thread: threadOf(projection),
  };
}

/** Adds older page rows for the runs a watcher follows, so a reconnect does not lose hand-offs. */
export function mergeThreadRunDetailsItems(
  details: ThreadRunDetails,
  items: ReadonlyArray<OrchestrationV2TurnItem>,
): ThreadRunDetails {
  if (items.length === 0) return details;
  const observed = observedRunIds(details.runs);
  const known = new Set(details.turnItems.map((item) => item.id));
  const added = items
    .filter(
      (item) =>
        item.runId !== null && observed.has(String(item.runId)) && !known.has(String(item.id)),
    )
    .map(compactTurnItem);
  if (added.length === 0) return details;
  return { ...details, turnItems: [...added, ...details.turnItems] };
}

export function applyThreadRunDetailsEvent(
  details: ThreadRunDetails,
  event: OrchestrationV2DomainEvent,
  projection: OrchestrationV2ThreadProjection,
): ThreadRunDetails {
  const runs = runsOf(projection);
  const observed = observedRunIds(runs);
  let next = retainObservedRuns(details, runs);
  if (
    next.thread.worktreePath !== (projection.thread.worktreePath ?? null) ||
    next.thread.branch !== (projection.thread.branch ?? null)
  ) {
    next = { ...next, thread: threadOf(projection) };
  }
  if (event.type === "message.updated") {
    const message = event.payload;
    if (
      message.role !== "assistant" ||
      message.runId === null ||
      !observed.has(String(message.runId))
    ) {
      return next;
    }
    const compact = compactMessage(message);
    const index = next.messages.findIndex((candidate) => candidate.id === compact.id);
    if (index !== -1) {
      const messages = next.messages.slice();
      messages[index] = compact;
      return { ...next, messages };
    }
    return { ...next, messages: [...next.messages, compact] };
  }
  if (event.type !== "turn-item.updated") return next;
  const item = event.payload;
  if (item.runId === null || !observed.has(String(item.runId))) return next;
  const compact = compactTurnItem(item);
  const index = next.turnItems.findIndex((candidate) => candidate.id === compact.id);
  if (index === -1) return { ...next, turnItems: [...next.turnItems, compact] };
  const turnItems = next.turnItems.slice();
  turnItems[index] = compact;
  return { ...next, turnItems };
}
