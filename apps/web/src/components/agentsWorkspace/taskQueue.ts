/**
 * The team's task queue. The manager queues tasks with its team_queue_* tools; whenever a member
 * is free, the team chat gives it the next task it may take, in the order To do shows them (urgent
 * ones are put on top), once the tasks they wait for are done. A fast member so takes more tasks
 * than a slow one, instead of the team waiting on the slowest.
 */

import {
  cardOfKey,
  cardReference,
  cardHolders,
  isCancelOnlyTask,
  memberHeldAfterFailure,
  sameCardWork,
  TEAM_AUTO_HANDOUT,
  teamMemberModelKey,
} from "@ortres/shared/teamWork";
import { msg } from "gt-react";

import type { SessionTurnView } from "./groupChat";
import { teamToolPattern } from "./teamToolName";
import type {
  AgentsWorkspaceState,
  ManagerInvolvement,
  WorkspaceAgent,
  WorkspaceGroupRequest,
  WorkspaceTask,
} from "./types";

/** One change the manager made to the queue with a team_queue_* tool, in the order it made them. */
export type QueueOp =
  | {
      readonly kind: "add";
      readonly key: string;
      readonly task: string;
      /** The number the server told the manager this new card gets. */
      readonly card?: number;
      /** The server put it on the board when the tool was called. */
      readonly made?: true;
      readonly to?: ReadonlyArray<string>;
      readonly exclude?: ReadonlyArray<string>;
      readonly after?: ReadonlyArray<string>;
      readonly urgent?: boolean;
      readonly review?: boolean;
      readonly worktree?: boolean;
    }
  | {
      readonly kind: "edit";
      readonly key: string;
      readonly task?: string;
      readonly to?: ReadonlyArray<string>;
      readonly exclude?: ReadonlyArray<string>;
      readonly after?: ReadonlyArray<string>;
      readonly urgent?: boolean;
      readonly review?: boolean;
    }
  | { readonly kind: "remove"; readonly key: string }
  | {
      readonly kind: "reorder";
      readonly key: string;
      /** Put it before this waiting task; left out places it at the end of the queue. */
      readonly before?: string;
      /** Its place in the queue, from 1; past the end is the end. */
      readonly position?: number;
    }
  | { readonly kind: "send"; readonly key: string; readonly to: string }
  /** A call whose input arrived cut down (a summary), so nothing in it can be applied. */
  | { readonly kind: "unreadable"; readonly tool: string };

export const QUEUE_TOOL = teamToolPattern("team_queue_(add|edit|remove|send|move)");

const text = (value: unknown): string | undefined =>
  typeof value === "string" && value.trim().length > 0 ? value.trim() : undefined;

const names = (value: unknown): ReadonlyArray<string> | undefined =>
  Array.isArray(value)
    ? value.flatMap((name) => {
        const clean = text(name)?.replace(/^@/, "").trim();
        return clean === undefined || clean === "" ? [] : [clean];
      })
    : undefined;

const flag = (value: unknown): boolean | undefined =>
  typeof value === "boolean" ? value : undefined;

/** Leaves out the fields a call did not give, so an edit changes only what it names. */
function given<T extends Record<string, unknown>>(
  fields: T,
): { [K in keyof T]?: Exclude<T[K], undefined> } {
  return Object.fromEntries(Object.entries(fields).filter(([, value]) => value !== undefined)) as {
    [K in keyof T]?: Exclude<T[K], undefined>;
  };
}

/**
 * The first card number a team_queue_add answer gave out (`Cards #73 to #75: ...`); its tasks
 * follow in order. Read from the text because harnesses wrap and shorten results differently.
 */
function firstNewCard(output: unknown): number | undefined {
  const found = /\bcards? #(\d{1,6})\b/i.exec(JSON.stringify(output) ?? "")?.[1];
  return found === undefined ? undefined : Number(found);
}

/** In the answer of a queue tool whose change the server made already (`BOARD_UPDATED`). */
const BOARD_UPDATED = "The board is updated now.";

/** The queue changes a run made, in order; a call the server refused is skipped. */
export function runQueueOps(view: SessionTurnView, runId: string): ReadonlyArray<QueueOp> {
  return (view.turnItems ?? []).flatMap((item): ReadonlyArray<QueueOp> => {
    if (item.runId !== runId || item.type !== "dynamic_tool" || item.status === "failed") return [];
    const kind = QUEUE_TOOL.exec(item.toolName ?? "")?.[1]?.toLowerCase();
    if (kind === undefined) return [];
    const raw = item.input;
    // A cut-down input is a string or { summary, truncated }: report it instead of reading nothing.
    if (
      typeof raw === "string" ||
      (typeof raw === "object" &&
        raw !== null &&
        (raw as { truncated?: unknown }).truncated === true)
    ) {
      return [{ kind: "unreadable", tool: `team_queue_${kind}` }];
    }
    const input = (raw ?? {}) as Record<string, unknown>;
    if (kind === "add") {
      const tasks = Array.isArray(input.tasks)
        ? (input.tasks as Array<Record<string, unknown>>)
        : [];
      const first = firstNewCard(item.output);
      const made = (JSON.stringify(item.output) ?? "").includes(BOARD_UPDATED);
      return tasks.flatMap((entry, index): ReadonlyArray<QueueOp> => {
        const key = text(entry.key);
        const task = text(entry.task);
        if (key === undefined || task === undefined) return [];
        return [
          {
            kind: "add",
            key,
            task,
            ...(first === undefined ? {} : { card: first + index }),
            ...(made ? { made } : {}),
            ...given({
              to: names(entry.to),
              exclude: names(entry.exclude),
              after: names(entry.after),
              urgent: flag(entry.urgent),
              review: flag(entry.review),
              worktree: flag(entry.worktree),
            }),
          },
        ];
      });
    }
    if (kind === "move") {
      const cards = Array.isArray(input.cards)
        ? input.cards.filter((card): card is number => typeof card === "number")
        : [];
      const start = typeof input.position === "number" ? input.position : 1;
      return cards.map((card, index) => ({
        kind: "reorder" as const,
        key: `card #${card}`,
        ...(typeof input.before === "number"
          ? { before: `card #${input.before}` }
          : { position: start + index }),
      }));
    }
    const key = text(input.key);
    if (kind === "edit" && key !== undefined) {
      return [
        {
          kind: "edit",
          key,
          ...given({
            task: text(input.task),
            to: names(input.to),
            exclude: names(input.exclude),
            after: names(input.after),
            urgent: flag(input.urgent),
            review: flag(input.review),
          }),
        },
      ];
    }
    if (kind === "remove") {
      return (names(input.keys) ?? []).map((one) => ({ kind: "remove", key: one }) as const);
    }
    if (kind === "send") {
      // Older servers send one `{ key, to }` per call.
      const sends = Array.isArray(input.tasks)
        ? (input.tasks as Array<Record<string, unknown>>)
        : [input];
      return sends.flatMap((entry): ReadonlyArray<QueueOp> => {
        const sendKey = text(entry.key);
        const to = text(entry.to)?.replace(/^@/, "").trim();
        return sendKey === undefined || to === undefined || to === ""
          ? []
          : [{ kind: "send", key: sendKey, to }];
      });
    }
    return [];
  });
}

/** A task still waiting in the queue: queued and not yet taken by a member. */
export const isWaitingInQueue = (task: WorkspaceTask): boolean =>
  task.queue !== undefined && task.status === "queued";

/**
 * The task a member started last. A task it took from the queue keeps `queue`, and its place in
 * the list from when it was queued, so neither says which one is newest.
 */
export function latestTaskOf(
  tasks: ReadonlyArray<WorkspaceTask>,
  agentId: string,
): WorkspaceTask | undefined {
  let latest: WorkspaceTask | undefined;
  for (const task of tasks) {
    if (task.agentId !== agentId || isWaitingInQueue(task)) continue;
    if (latest === undefined || task.startedAt >= latest.startedAt) latest = task;
  }
  return latest;
}

const sameKey = (a: string, b: string) => a.trim().toLowerCase() === b.trim().toLowerCase();

/** `to: ["any"]` in a queue call: any free member may take the card. */
export const isAnyMember = (name: string) => /^(?:any|any member|anyone)$/i.test(name.trim());

/**
 * Whether the queue gives a card out by itself, from a call's `to` and `exclude`: names or "any"
 * do; an "anyone except" list does; nothing at all leaves it manual, in the pool for a hand-out.
 */
function autoFrom(
  to: ReadonlyArray<string> | undefined,
  exclude: ReadonlyArray<string> | undefined,
) {
  return (to ?? []).length > 0 || (exclude ?? []).length > 0;
}

/** The member already running this work (a sent task not yet done), if any. */
export function runningWorkOwner(
  tasks: ReadonlyArray<WorkspaceTask>,
  members: ReadonlyArray<WorkspaceAgent>,
  work: string,
): WorkspaceAgent | undefined {
  const task = tasks.find(
    (candidate) =>
      !isWaitingInQueue(candidate) &&
      (candidate.status === "running" || candidate.status === "queued") &&
      members.some((member) => member.id === candidate.agentId) &&
      sameCardWork(candidate, work),
  );
  return task === undefined ? undefined : members.find((member) => member.id === task.agentId);
}

/**
 * Applies the manager's queue changes to the team's tasks. Names that match no member and keys
 * that match no waiting task are reported back as notes for the chat, not guessed at.
 */
export function applyQueueOps(
  state: Pick<AgentsWorkspaceState, "agents" | "tasks" | "cards" | "groupRequests">,
  input: {
    readonly groupId: string;
    readonly managerId: string;
    readonly ops: ReadonlyArray<QueueOp>;
    readonly at: string;
    readonly newId: () => string;
    /** The task the manager was working on, so replies to queued tasks go up its chain. */
    readonly parentTaskId?: string;
    readonly depth: number;
    /** The team's hand-off limit; new work past it is refused like a deep hand-off. */
    readonly handoffLimit?: number;
    /** Tasks whose runs were stopped (by the user or this turn's cancels): not work in progress. */
    readonly stoppedTaskIds?: ReadonlySet<string>;
    /** The user made these changes on the board, not the manager with its tools. */
    readonly byUser?: boolean;
  },
): {
  readonly tasks: ReadonlyArray<WorkspaceTask>;
  readonly notes: ReadonlyArray<string>;
  /** Cards that got another number than the manager was told, because someone took it meanwhile. */
  readonly renumbered: ReadonlyMap<number, number>;
} {
  const members = state.agents.filter(
    (agent) => agent.groupId === input.groupId && agent.id !== input.managerId,
  );
  const notes: Array<string> = [];
  /** Tasks added or re-keyed by this call whose `after` keys must be pinned to task ids. */
  const resolveAfter = new Set<string>();
  const tooDeep =
    input.handoffLimit !== undefined &&
    input.depth > input.handoffLimit &&
    input.ops.some((op) => op.kind === "add");
  if (tooDeep) {
    notes.push(
      msg(
        "Stopped handing out: this request already went through {count} hand-offs. Reply in the chat to continue.",
        { count: input.handoffLimit ?? 0 },
      ),
    );
  }
  const idsOf = (wanted: ReadonlyArray<string> | undefined): ReadonlyArray<string> | undefined => {
    if (wanted === undefined) return undefined;
    return wanted.flatMap((name) => {
      const member = members.find((candidate) => sameKey(candidate.name, name));
      if (member === undefined) {
        notes.push(msg("The queue has no member named @{name}.", { name }));
        return [];
      }
      return [member.id];
    });
  };
  let tasks = [...state.tasks];
  const teamIds = new Set([...members.map((member) => member.id), input.managerId]);
  const onCard = (task: WorkspaceTask, card: number) =>
    task.card === card &&
    (task.queue === undefined ? teamIds.has(task.agentId) : task.queue.groupId === input.groupId);
  /** Runs that wait for the user's Continue: their tasks read as stopped, yet a member has them. */
  const waitingRuns = new Set(
    (state.groupRequests ?? []).flatMap((request) =>
      request.status === "running" && request.interrupted !== undefined
        ? [request.handoffTaskId]
        : [],
    ),
  );
  const inHand = (task: WorkspaceTask) => isInHand(task) || waitingRuns.has(task.id);
  /** Takes tasks off the board; a card that waited for finished ones among them no longer does. */
  const takeOff = (gone: ReadonlySet<WorkspaceTask>) => {
    const before = tasks;
    tasks = before.flatMap((task) => {
      if (gone.has(task)) return [];
      const { queue } = task;
      const after = queue?.after ?? [];
      const met = satisfiedDependencies(task, before);
      const waits = after.map((key) => {
        const finished = met.get(key);
        return finished === undefined || !gone.has(finished);
      });
      if (queue === undefined || !waits.includes(false)) return [task];
      const left = (list: ReadonlyArray<string>) => list.filter((_, index) => waits[index]);
      const afterIds = queue.afterIds === undefined ? {} : { afterIds: left(queue.afterIds) };
      return [{ ...task, queue: { ...queue, after: left(after), ...afterIds } }];
    });
  };
  const cardTaken = (card: number) =>
    (state.cards ?? []).some(
      (candidate) => candidate.groupId === input.groupId && candidate.number === card,
    ) || tasks.some((task) => onCard(task, card));
  const renumbered = new Map<number, number>();
  const cardFor = (op: Extract<QueueOp, { kind: "add" }>): number | undefined => {
    const named = cardReference(op.task);
    if (op.card === undefined || (named !== null && cardTaken(named))) return undefined;
    if (!cardTaken(op.card)) return op.card;
    const used = [
      ...(state.cards ?? []).flatMap((card) =>
        card.groupId === input.groupId ? [card.number] : [],
      ),
      ...tasks.flatMap((task) =>
        task.card !== undefined && onCard(task, task.card) ? [task.card] : [],
      ),
      ...input.ops.flatMap((other) =>
        other.kind === "add" && other.card !== undefined ? [other.card] : [],
      ),
    ];
    const card = Math.max(...used) + 1;
    renumbered.set(op.card, card);
    return card;
  };
  // Cards this call puts on top keep the order it names them in.
  let placedOnTop = 0;
  const putOnTop = (id: string) => {
    placedOnTop += 1;
    tasks = placeInQueue(tasks, input.groupId, id, placedOnTop);
  };
  // Leftovers: a waiting entry whose work a member already runs or has finished elsewhere is
  // stale. Drop it (with a note) instead of leaving the manager to notice and remove it by hand.
  const settledTitles = tasks.filter(
    (task) =>
      !isWaitingInQueue(task) &&
      (task.status === "running" || task.status === "completed" || task.status === "failed") &&
      members.some((member) => member.id === task.agentId),
  );
  for (const stale of tasks.filter(
    (task) => isWaitingInQueue(task) && task.queue?.groupId === input.groupId,
  )) {
    if (settledTitles.some((done) => sameCardWork(done, stale.title))) {
      tasks = tasks.filter((task) => task.id !== stale.id);
      notes.push(
        msg("Dropped {key} from the queue: that work is already running or done.", {
          key: stale.queue!.key,
        }),
      );
    }
  }
  const waiting = (key: string) => {
    const named = cardOfKey(key);
    const card = named === null ? null : (renumbered.get(named) ?? named);
    return tasks.findIndex(
      (task) =>
        isWaitingInQueue(task) &&
        task.queue?.groupId === input.groupId &&
        (card === null ? sameKey(task.queue.key, key) : task.card === card),
    );
  };
  for (const op of input.ops) {
    if (op.kind === "unreadable") {
      notes.push(
        msg(
          "A {tool} call was too large to read, so the queue did not change. Queue fewer tasks per call.",
          { tool: op.tool },
        ),
      );
      continue;
    }
    if (op.kind === "add") {
      if (tooDeep || op.made === true) continue;
      // A task that only cancels work is not new work: stop the run with team_cancel, or remove
      // the waiting entry with team_queue_remove, instead of queueing the instruction itself.
      if (isCancelOnlyTask(op.task)) {
        notes.push(
          msg(
            "Not queued: {key} only cancels work. Use team_cancel to stop a run, or team_queue_remove to drop a waiting entry.",
            { key: op.key },
          ),
        );
        continue;
      }
      if (waiting(op.key) !== -1) {
        notes.push(msg("The queue already has a task called {key}.", { key: op.key }));
        continue;
      }
      // Work a member already runs, or that waits under another key, would be done twice.
      const owner = runningWorkOwner(
        tasks.filter((task) => input.stoppedTaskIds?.has(task.id) !== true),
        members,
        op.task,
      );
      if (owner !== undefined) {
        notes.push(
          msg("Not queued: @{name} is already working on {key}. One member per task.", {
            name: owner.name,
            key: op.key,
          }),
        );
        continue;
      }
      const twin = tasks.find(
        (task) =>
          isWaitingInQueue(task) &&
          task.queue?.groupId === input.groupId &&
          sameCardWork(task, op.task),
      );
      if (twin?.queue !== undefined) {
        notes.push(
          msg("Not queued: {key} is the same work as {other}, which is already waiting.", {
            key: op.key,
            other: twin.queue.key,
          }),
        );
        continue;
      }
      const pool = idsOf(op.to?.filter((name) => !isAnyMember(name))) ?? [];
      const exclude = idsOf(op.exclude) ?? [];
      const manual = !autoFrom(op.to, op.exclude);
      const sentByUser = input.byUser === true && pool.length > 0;
      const id = input.newId();
      const card = cardFor(op);
      resolveAfter.add(id);
      tasks.push({
        id,
        // The manager holds it until a member takes it, so it counts as the team's work.
        agentId: input.managerId,
        title: op.task,
        status: "queued",
        progress: 0,
        startedAt: input.at,
        finishedAt: null,
        result: "",
        assignedBy: input.managerId,
        depth: input.depth,
        ...(card === undefined ? {} : { card }),
        ...(input.parentTaskId === undefined ? {} : { parentTaskId: input.parentTaskId }),
        ...(op.worktree === undefined ? {} : { worktree: op.worktree }),
        queue: {
          groupId: input.groupId,
          key: op.key,
          ...(manual ? { manual: true } : {}),
          ...(sentByUser ? { sentByUser: true } : {}),
          ...(pool.length === 0 ? {} : { pool }),
          ...(exclude.length === 0 ? {} : { exclude }),
          ...(op.after === undefined || op.after.length === 0 ? {} : { after: op.after }),
          ...(op.urgent === true ? { urgent: true } : {}),
          ...(op.review === true ? { review: true } : {}),
        },
      });
      if (op.urgent === true) putOnTop(id);
      continue;
    }
    const index = waiting(op.key);
    const current = tasks[index];
    if (current?.queue === undefined) {
      if (op.kind === "remove") {
        const card =
          cardOfKey(op.key) ??
          tasks.findLast(
            (task) => task.queue?.groupId === input.groupId && sameKey(task.queue.key, op.key),
          )?.card;
        const held = card === undefined ? [] : tasks.filter((task) => onCard(task, card));
        if (cardHolders(held, input.managerId).some(inHand)) {
          notes.push(
            msg("Not removed: a member is still working on card #{card}.", { card: card! }),
          );
          continue;
        }
        if (held.length > 0) {
          takeOff(new Set(held));
          continue;
        }
      }
      notes.push(msg("No task called {key} is waiting in the queue.", { key: op.key }));
      continue;
    }
    if (op.kind === "remove") {
      const rest = tasks.filter(
        (task) => task !== current && current.card !== undefined && onCard(task, current.card),
      );
      // Earlier work stands on its own when it finished; what was taken back leaves with the card.
      const keepsCard = cardHolders([current, ...rest], input.managerId).some(
        (task) => task !== current && (inHand(task) || task.status === "completed"),
      );
      const gone = new Set([
        current,
        ...rest.filter((task) => !keepsCard || task.returned === true),
      ]);
      takeOff(gone);
      continue;
    }
    if (op.kind === "reorder") {
      const order = queuedTasks(tasks, input.groupId).filter((task) => task.id !== current.id);
      const before = op.before === undefined ? undefined : tasks[waiting(op.before)];
      if (op.before !== undefined && before === undefined) {
        notes.push(msg("No task called {key} is waiting in the queue.", { key: op.before }));
        continue;
      }
      const position =
        before === undefined
          ? (op.position ?? order.length + 1)
          : order.findIndex((task) => task.id === before.id) + 1;
      // Before itself: it already stands there.
      if (position > 0) tasks = placeInQueue(tasks, input.groupId, current.id, position);
      continue;
    }
    if (op.kind === "send") {
      const [memberId] = idsOf([op.to]) ?? [];
      if (memberId === undefined) continue;
      const { manual: _manual, ...sent } = current.queue;
      tasks[index] = {
        ...current,
        queue: {
          ...sent,
          pool: [memberId],
          next: true,
          ...(input.byUser === true ? { sentByUser: true } : {}),
        },
      };
      putOnTop(current.id);
      continue;
    }
    const pool = idsOf(op.to?.filter((name) => !isAnyMember(name)));
    const exclude = idsOf(op.exclude);
    // A new `to` decides again whether the queue hands it out by itself: `[]` makes it manual.
    const nextManual =
      op.to === undefined
        ? current.queue.manual === true && (op.exclude === undefined || op.exclude.length === 0)
        : !autoFrom(op.to, op.exclude ?? current.queue.exclude);
    const {
      manual: _manual,
      pool: _pool,
      exclude: _exclude,
      after: _after,
      afterIds: _afterIds,
      urgent: _urgent,
      review: _review,
      sentByUser: _sentByUser,
      ...rest
    } = current.queue;
    if (op.after !== undefined) resolveAfter.add(current.id);
    const nextPool = pool ?? current.queue.pool ?? [];
    const nextExclude = exclude ?? current.queue.exclude ?? [];
    const nextAfter = op.after ?? current.queue.after ?? [];
    const nextUrgent = op.urgent ?? current.queue.urgent ?? false;
    const nextReview = op.review ?? current.queue.review ?? false;
    tasks[index] = {
      ...current,
      ...(op.task === undefined ? {} : { title: op.task }),
      queue: {
        ...rest,
        ...(nextManual ? { manual: true } : {}),
        ...((op.to === undefined ? _sentByUser === true : input.byUser === true) &&
        nextPool.length > 0
          ? { sentByUser: true }
          : {}),
        ...(nextPool.length === 0 ? {} : { pool: nextPool }),
        ...(nextExclude.length === 0 ? {} : { exclude: nextExclude }),
        ...(nextAfter.length === 0 ? {} : { after: nextAfter }),
        ...(nextUrgent ? { urgent: true } : {}),
        ...(nextReview ? { review: true } : {}),
      },
    };
    if (op.urgent === true) putOnTop(current.id);
  }
  const resolved = tasks.map((task) => {
    if (task.queue === undefined || !resolveAfter.has(task.id)) return task;
    const after = task.queue.after ?? [];
    if (after.length === 0) return task;
    const ids = after.map(
      (key) =>
        tasks.find(
          (other) =>
            other.id !== task.id &&
            other.queue?.groupId === task.queue?.groupId &&
            other.queue !== undefined &&
            isWaitingInQueue(other) &&
            sameKey(other.queue.key, key),
        )?.id,
    );
    const resolvedIds = ids.filter((id): id is string => id !== undefined);
    // Leave the keys as they are when one cannot be pinned, so a missing key never runs early.
    if (resolvedIds.length !== ids.length) return task;
    return { ...task, queue: { ...task.queue, afterIds: resolvedIds } };
  });
  return { tasks: resolved, notes, renumbered };
}

/**
 * The completed tasks that satisfy a queued task's `after`, by key. Keys are pinned to task ids
 * when the task is queued, so an older completed task with a reused key never satisfies them.
 * Tasks queued before ids existed fall back to a completion at or after this task was queued.
 */
function satisfiedDependencies(
  task: WorkspaceTask,
  tasks: ReadonlyArray<WorkspaceTask>,
): ReadonlyMap<string, WorkspaceTask> {
  const after = task.queue?.after ?? [];
  const done = new Map<string, WorkspaceTask>();
  if (after.length === 0) return done;
  const ids = task.queue?.afterIds;
  if (ids !== undefined) {
    ids.forEach((id, index) => {
      const key = after[index];
      if (key === undefined) return;
      const other = tasks.find(
        (candidate) => candidate.id === id && candidate.status === "completed",
      );
      if (other !== undefined) done.set(key, other);
    });
    return done;
  }
  const queuedAt = Date.parse(task.startedAt);
  for (const key of after) {
    const other = tasks.find(
      (candidate) =>
        candidate.queue?.groupId === task.queue?.groupId &&
        candidate.queue !== undefined &&
        sameKey(candidate.queue.key, key) &&
        candidate.status === "completed" &&
        candidate.finishedAt !== null &&
        Date.parse(candidate.finishedAt) >= queuedAt,
    );
    if (other !== undefined) done.set(key, other);
  }
  return done;
}

/** Whether the tasks this one waits for are all done. */
export function unblocked(task: WorkspaceTask, tasks: ReadonlyArray<WorkspaceTask>): boolean {
  const after = task.queue?.after ?? [];
  const done = satisfiedDependencies(task, tasks);
  return after.every((key) => done.has(key));
}

/**
 * Every waiting task across teams, in the order they are given out: their order in the list, which
 * is the number To do shows. Urgent and "next" cards are put on top when they are marked.
 */
export function orderWaiting(tasks: ReadonlyArray<WorkspaceTask>): ReadonlyArray<WorkspaceTask> {
  return tasks.filter(isWaitingInQueue);
}

/** Moves a waiting task to a place in its team's queue, from 1; past the end is the end. */
export function placeInQueue(
  tasks: ReadonlyArray<WorkspaceTask>,
  groupId: string,
  taskId: string,
  position: number,
): Array<WorkspaceTask> {
  const moved = tasks.find((task) => task.id === taskId);
  const rest = tasks.filter((task) => task.id !== taskId);
  if (moved === undefined) return rest;
  const order = queuedTasks(rest, groupId);
  const before = order[Math.max(1, Math.floor(position)) - 1];
  const last = order.at(-1);
  const at =
    before !== undefined
      ? rest.indexOf(before)
      : last === undefined
        ? rest.length
        : rest.indexOf(last) + 1;
  rest.splice(at, 0, moved);
  return rest;
}

/** Whether a member has this task now, running or about to start. */
const isInHand = (task: WorkspaceTask): boolean =>
  task.status === "running" || (task.status === "queued" && !isWaitingInQueue(task));

/** The waiting tasks of a team, in the order they are given out. */
export function queuedTasks(
  tasks: ReadonlyArray<WorkspaceTask>,
  groupId: string,
): ReadonlyArray<WorkspaceTask> {
  return orderWaiting(tasks).filter((task) => task.queue?.groupId === groupId);
}

/** Whether a waiting card is for this member: one it names, or anyone it does not exclude. */
export function mayTake(task: Pick<WorkspaceTask, "queue">, memberId: string): boolean {
  const pool = task.queue?.pool ?? [];
  return (
    task.queue?.exclude?.includes(memberId) !== true &&
    (pool.length === 0 || pool.includes(memberId))
  );
}

/** Whether a waiting card goes out only when someone hands it out. */
export function waitsForHand(task: Pick<WorkspaceTask, "queue">): boolean {
  if (task.queue?.sentByUser === true) return false;
  return task.queue?.manual === true || !TEAM_AUTO_HANDOUT;
}

/**
 * Whether a member's latest team task was stopped and still waits for the user (Continue, Done or
 * a new hand-off): the queue never gives such a member new work by itself.
 */
export function stoppedByUser(
  state: Pick<AgentsWorkspaceState, "tasks" | "groupRequests">,
  agentId: string,
): boolean {
  const latest = latestTaskOf(state.tasks, agentId);
  // A card taken back from it (team_task_return) leaves the member free for other work.
  if (latest?.status !== "stopped" || latest.returned === true) return false;
  const request = (state.groupRequests ?? []).findLast(
    (candidate) => candidate.handoffTaskId === latest.id,
  );
  // A run the manager cancelled, or one that was lost, does not wait for the user.
  return (
    request === undefined || (request.stopRequested === true && request.cancelledBy === undefined)
  );
}

/**
 * Failed runs to start again now that the user changed their member's model: the member goes back
 * to its own card, not on to a new one that leaves the failed card behind. A card someone else
 * worked on since (a take-over) is not taken back.
 */
export function requestsToRetry(
  state: Pick<AgentsWorkspaceState, "agents" | "tasks" | "groupRequests">,
  groupId: string,
  managerId: string,
): ReadonlyArray<WorkspaceGroupRequest> {
  const requests = state.groupRequests ?? [];
  return state.agents.flatMap((agent) => {
    if (agent.groupId !== groupId || agent.id === managerId || agent.pausedByUser === true) {
      return [];
    }
    const own = requests.filter((request) => request.agentId === agent.id);
    if (own.some((request) => request.status === "running")) return [];
    const request = own.toSorted((a, b) => a.createdAt.localeCompare(b.createdAt)).at(-1);
    if (
      request?.status !== "failed" ||
      request.failedOn === undefined ||
      request.failedOn === teamMemberModelKey(agent)
    ) {
      return [];
    }
    const task = latestTaskOf(state.tasks, agent.id);
    if (
      task?.status !== "failed" ||
      task.id !== request.handoffTaskId ||
      task.card === undefined ||
      state.tasks.some(
        (other) =>
          other.id !== task.id &&
          other.card === task.card &&
          state.agents.some(
            (candidate) => candidate.id === other.agentId && candidate.groupId === groupId,
          ) &&
          other.startedAt >= task.startedAt,
      )
    ) {
      return [];
    }
    return [request];
  });
}

/**
 * Which free member takes which waiting task now. A member is free when it is not the manager,
 * is not paused by the user, has no request running or about to start, has no card of its own to
 * go back to, and did not just fail on the model it still runs (memberHeldAfterFailure). Each
 * takes the first task it may: one named for it or for anyone, never one that excludes it.
 */
export function queueDispatch(
  state: Pick<AgentsWorkspaceState, "agents" | "tasks" | "groupRequests">,
  input: {
    readonly groupId: string;
    readonly managerId: string;
    /** The team's hand-off limit; work queued deeper than this is not sent. */
    readonly handoffLimit?: number;
    /** Members whose next run is being started, before its request is in the state. */
    readonly starting?: ReadonlySet<string>;
  },
): ReadonlyArray<{ readonly agent: WorkspaceAgent; readonly task: WorkspaceTask }> {
  const busy = new Set(
    (state.groupRequests ?? [])
      .filter((request) => request.status === "running")
      .map((request) => request.agentId),
  );
  for (const request of requestsToRetry(state, input.groupId, input.managerId)) {
    busy.add(request.agentId);
  }
  const free = state.agents.filter(
    (agent) =>
      agent.groupId === input.groupId &&
      input.starting?.has(agent.id) !== true &&
      agent.id !== input.managerId &&
      agent.pausedByUser !== true &&
      !busy.has(agent.id),
  );
  const taken = new Set<string>();
  const out: Array<{ agent: WorkspaceAgent; task: WorkspaceTask }> = [];
  const teamMembers = state.agents.filter(
    (agent) => agent.groupId === input.groupId && agent.id !== input.managerId,
  );
  const waiting = queuedTasks(state.tasks, input.groupId).filter(
    (task) =>
      !waitsForHand(task) &&
      unblocked(task, state.tasks) &&
      (input.handoffLimit === undefined || (task.depth ?? 1) <= input.handoffLimit) &&
      // Work a member already runs waits until it is done, not for a second member.
      runningWorkOwner(state.tasks, teamMembers, task.title) === undefined,
  );
  for (const task of waiting) {
    const agent = free.find(
      (candidate) =>
        !taken.has(candidate.id) &&
        // The user's Send now reaches a member they stopped, or one whose last run failed.
        (task.queue?.sentByUser === true ||
          (!memberHeldAfterFailure(state, candidate) && !stoppedByUser(state, candidate.id))) &&
        mayTake(task, candidate.id),
    );
    if (agent === undefined) continue;
    taken.add(agent.id);
    out.push({ agent, task });
  }
  return out;
}

/** What an earlier member did on a card taken back to To do, for whoever takes it next. */
export function workSoFarText(task: Pick<WorkspaceTask, "workSoFar">): string {
  const work = (task.workSoFar ?? "").trim();
  // oxlint-disable-next-line t3code/no-untranslated-copy -- sent to the agent
  return work === "" ? "" : `Work so far (by an earlier member):\n${work}`;
}

/** Why a waiting card is not given out yet, for its line on the board. */
export type QueueWait =
  | { readonly kind: "after"; readonly tasks: ReadonlyArray<string> }
  /** The team waits for the user since the app started (teamStartupHold). */
  | { readonly kind: "held" }
  | { readonly kind: "busy" | "paused" | "stopped"; readonly names: ReadonlyArray<string> };

/**
 * What keeps each waiting card from going out: work it must wait for, or the members it is for all
 * being busy, paused or stopped. A card for anyone, or one the manager hands out, has no reason.
 */
export function queueWaits(
  state: Pick<AgentsWorkspaceState, "agents" | "tasks" | "groupRequests">,
  groupId: string,
  held = false,
): ReadonlyMap<string, QueueWait> {
  const waits = new Map<string, QueueWait>();
  const working = new Set(
    (state.groupRequests ?? []).flatMap((request) =>
      request.status === "running" ? [request.agentId] : [],
    ),
  );
  for (const task of state.tasks) {
    if (task.status === "running") working.add(task.agentId);
  }
  for (const task of queuedTasks(state.tasks, groupId)) {
    const done = satisfiedDependencies(task, state.tasks);
    const open = (task.queue?.after ?? []).flatMap((key, index) => {
      if (done.has(key)) return [];
      const id = task.queue?.afterIds?.[index];
      const card = state.tasks.find((other) =>
        id === undefined
          ? other.queue?.groupId === groupId && sameKey(other.queue.key, key)
          : other.id === id,
      )?.card;
      return [card === undefined ? key : `#${card}`];
    });
    if (open.length > 0) {
      waits.set(task.id, { kind: "after", tasks: open });
      continue;
    }
    if (waitsForHand(task)) continue;
    const pool = state.agents.filter((agent) => task.queue?.pool?.includes(agent.id) === true);
    const ready = () => {
      if (held) waits.set(task.id, { kind: "held" });
    };
    if (pool.length === 0) {
      ready();
      continue;
    }
    const reasonOf = (agent: WorkspaceAgent) =>
      agent.pausedByUser === true
        ? "paused"
        : working.has(agent.id)
          ? "busy"
          : task.queue?.sentByUser !== true &&
              (memberHeldAfterFailure(state, agent) || stoppedByUser(state, agent.id))
            ? "stopped"
            : null;
    const reasons = pool.map(reasonOf);
    const first = reasons[0];
    if (first === undefined || first === null || reasons.includes(null)) {
      ready();
      continue;
    }
    waits.set(task.id, {
      kind: reasons.every((reason) => reason === first) ? first : "busy",
      names: pool.map((agent) => agent.name),
    });
  }
  return waits;
}

/**
 * What a member is sent for a queued task: the task, and the results of the tasks it waited
 * for, since the member may not have seen them.
 */
export function queuedTaskText(task: WorkspaceTask, tasks: ReadonlyArray<WorkspaceTask>): string {
  const done = satisfiedDependencies(task, tasks);
  const before = (task.queue?.after ?? []).flatMap((key) => {
    const dependency = done.get(key);
    return dependency === undefined || dependency.result.trim() === ""
      ? []
      : [`Result of "${dependency.queue?.key ?? key}":\n${dependency.result.trim()}`];
  });
  return [task.title, workSoFarText(task), ...before].filter((part) => part !== "").join("\n\n");
}

/** Marks a waiting task as given to a member, so it leaves the queue. */
export function takeQueuedTask(
  tasks: ReadonlyArray<WorkspaceTask>,
  taskId: string,
  agentId: string,
  /** When the member takes it. The task's start time was when it was queued, hours earlier. */
  at: string,
): ReadonlyArray<WorkspaceTask> {
  return tasks.map((task) =>
    task.id === taskId && isWaitingInQueue(task)
      ? { ...task, agentId, status: "running", startedAt: at }
      : task,
  );
}

/**
 * Whether a member's reply should wake whoever asked. A reply to a hand-off always does; a reply
 * to a queued task depends on the team's setting (see ManagerInvolvement). Trouble and the end,
 * when nobody is working any more, always wake it. A reply that does not wake it waits with the
 * others and is read on its next turn.
 */
export function managerWakes(
  state: Pick<AgentsWorkspaceState, "tasks" | "groupRequests">,
  input: {
    readonly requestId: string;
    readonly managerId: string;
    readonly involvement: ManagerInvolvement;
  },
): boolean {
  const request = (state.groupRequests ?? []).find((candidate) => candidate.id === input.requestId);
  const task = state.tasks.find((candidate) => candidate.id === request?.handoffTaskId);
  if (request === undefined || task?.queue === undefined) return true;
  if (input.involvement === "high" || task.status === "failed") return true;
  const working = (state.groupRequests ?? []).some(
    (candidate) =>
      candidate.groupId === request.groupId &&
      candidate.status === "running" &&
      // A run held for Continue is not working (see isAgentBusy).
      candidate.interrupted === undefined &&
      candidate.agentId !== input.managerId,
  );
  if (!working) return true;
  if (input.involvement === "low") return false;
  // Balanced: results it asked to check, and a queue about to run dry so it can add more.
  if (task.queue.review === true || queuedTasks(state.tasks, request.groupId).length <= 1) {
    return true;
  }
  // And a member the queue leaves idle: every task still waiting is for someone else (or waits
  // on another), so only the manager can give it work. Counting the whole queue left members
  // idle while tasks pinned to busy members kept it "full".
  return leftIdle(state, request.groupId, request.agentId);
}

/** Whether a member that just finished has no work: none running and no waiting task it may take. */
function leftIdle(
  state: Pick<AgentsWorkspaceState, "tasks" | "groupRequests">,
  groupId: string,
  memberId: string,
): boolean {
  const busy =
    (state.groupRequests ?? []).some(
      (candidate) => candidate.agentId === memberId && candidate.status === "running",
    ) ||
    state.tasks.some(
      (candidate) => candidate.agentId === memberId && candidate.status === "running",
    );
  if (busy) return false;
  return !queuedTasks(state.tasks, groupId).some((waiting) => {
    // A manual card reaches a member only through the manager, so it leaves the member idle.
    if (waitsForHand(waiting)) return false;
    return unblocked(waiting, state.tasks) && mayTake(waiting, memberId);
  });
}

/** How the queue stands, for the manager's wake turn: how many wait and which are stuck. */
export function queueSummary(
  state: Pick<AgentsWorkspaceState, "agents" | "tasks" | "groupRequests">,
  input: { readonly groupId: string; readonly managerId: string },
): string {
  const waiting = queuedTasks(state.tasks, input.groupId);
  if (waiting.length === 0) return "";
  const stuck = waiting.filter((task) => !unblocked(task, state.tasks));
  const members = state.agents.filter(
    (agent) => agent.groupId === input.groupId && agent.id !== input.managerId,
  );
  // Who each task waits for, and work a member already runs: neither is free work to hand out.
  const describe = (task: WorkspaceTask, index: number) => {
    const pool = (task.queue?.pool ?? []).flatMap((id) => {
      const name = members.find((member) => member.id === id)?.name;
      return name === undefined ? [] : [`@${name}`];
    });
    const owner = runningWorkOwner(state.tasks, members, task.title);
    return [
      `${index + 1}. ${task.queue?.key ?? ""}`,
      pool.length === 0 ? "" : ` for ${pool.join(", ")}`,
      owner === undefined
        ? ""
        : ` (@${owner.name} is already doing this work; remove it with team_queue_remove)`,
      task.card === undefined ? "" : ` = card #${task.card}`,
      waitsForHand(task) ? ", waits for you" : "",
    ].join("");
  };
  const manual = waiting.some(waitsForHand);
  return [
    `Queue: ${waiting.length} task(s) waiting, in order (${waiting.map(describe).join("; ")}).`,
    manual
      ? "A card that waits for you goes out only when you hand it out: one team_send with `tasks: [{ card: N, to: name }]`, one card per free member. The others are already on their way; don't hand those out yourself."
      : "Queued work is given out automatically; don't hand it out yourself.",
    stuck.length === 0
      ? ""
      : `Waiting on tasks that are not done: ${stuck.map((task) => task.queue?.key).join(", ")}.`,
  ]
    .filter((line) => line.length > 0)
    .join(" ");
}
