import { cardReference, cardWork } from "@ortres/shared/teamWork";
import { msg } from "gt-react";

import { workSoFarText } from "./taskQueue";
import type { AgentsWorkspaceState, TeamCard, WorkspaceTask } from "./types";

/** The team a task belongs to: its member's, or the queue's while nobody has taken it. */
function taskGroupId(
  state: Pick<AgentsWorkspaceState, "agents">,
  task: WorkspaceTask,
): string | null {
  return (
    task.queue?.groupId ?? state.agents.find((agent) => agent.id === task.agentId)?.groupId ?? null
  );
}

/**
 * Gives every team task a stable, never reused card number (`#N`). A retry or take-over keeps its
 * card; work handed on (`parentTaskId`) or under one shared brief (`cardBatch`) is a child card;
 * work naming `card #N` joins that card. Idempotent: numbered states come back unchanged.
 */
export function withTaskCards<
  S extends Pick<AgentsWorkspaceState, "agents" | "groups" | "tasks" | "cards">,
>(state: S): S {
  if (state.tasks.every((task) => task.card !== undefined || taskGroupId(state, task) === null)) {
    return state;
  }
  const last = new Map<string, number>();
  const seen = (groupId: string, number: number | undefined) => {
    if (number !== undefined) last.set(groupId, Math.max(last.get(groupId) ?? 0, number));
  };
  for (const group of state.groups) seen(group.id, group.cardCount);
  for (const card of state.cards ?? []) seen(card.groupId, card.number);
  for (const task of state.tasks) {
    const groupId = taskGroupId(state, task);
    if (groupId !== null) seen(groupId, task.card);
  }
  // The cards each team has, so work naming one joins it and a typo makes no new number.
  const existing = new Set<string>();
  for (const card of state.cards ?? []) existing.add(`${card.groupId}:${card.number}`);
  for (const task of state.tasks) {
    const groupId = taskGroupId(state, task);
    if (groupId !== null && task.card !== undefined) existing.add(`${groupId}:${task.card}`);
  }
  const next = (groupId: string) => {
    const number = (last.get(groupId) ?? 0) + 1;
    last.set(groupId, number);
    return number;
  };

  const cards = [...(state.cards ?? [])];
  const byId = new Map(state.tasks.map((task) => [task.id, task]));
  const done = new Map<string, WorkspaceTask>();
  const numbered = (task: WorkspaceTask, trail: ReadonlySet<string> = new Set()): WorkspaceTask => {
    const ready = done.get(task.id);
    if (ready !== undefined) return ready;
    const groupId = taskGroupId(state, task);
    if (task.card !== undefined || groupId === null || trail.has(task.id)) {
      done.set(task.id, task);
      return task;
    }
    const within = new Set([...trail, task.id]);
    const cardOf = (id: string | undefined) => {
      const other = id === undefined ? undefined : byId.get(id);
      return other === undefined ? undefined : numbered(other, within).card;
    };
    const parentOfTask = cardOf(task.parentTaskId);
    let cardParent = parentOfTask;
    if (task.cardBatch !== undefined) {
      const batch = task.cardBatch;
      let card = cards.find((candidate) => candidate.key === batch.key);
      if (card === undefined) {
        card = {
          number: next(groupId),
          groupId,
          title: batch.title,
          key: batch.key,
          ...(parentOfTask === undefined ? {} : { parent: parentOfTask }),
        } satisfies TeamCard;
        cards.push(card);
      }
      cardParent = card.number;
    }
    const named = cardReference(task.title);
    const card =
      cardOf(task.supersedes) ??
      (named !== null && existing.has(`${groupId}:${named}`) ? named : undefined) ??
      next(groupId);
    existing.add(`${groupId}:${card}`);
    const result: WorkspaceTask = {
      ...task,
      card,
      ...(cardParent === undefined || cardParent === card ? {} : { cardParent }),
    };
    done.set(task.id, result);
    return result;
  };
  const tasks = state.tasks.map((task) => numbered(task));
  return {
    ...state,
    tasks,
    cards,
    groups: state.groups.map((group) =>
      last.has(group.id) && last.get(group.id) !== group.cardCount
        ? { ...group, cardCount: last.get(group.id)! }
        : group,
    ),
  };
}

/** Where a card stands on the team's board, left to right. */
export type CardStage = "todo" | "working" | "checking" | "needs-you" | "done";

export const CARD_STAGE_LABEL: Readonly<Record<CardStage, string>> = {
  todo: msg("To do"),
  working: msg("Working"),
  checking: msg("Checking"),
  "needs-you": msg("Needs you"),
  done: msg("Done"),
};

/** A card on the team's board, as the team chat has moved it. */
export interface BoardCard {
  readonly number: number;
  readonly title: string;
  readonly stage: CardStage;
  /** The newest task on the card; absent for a parent card that is no task itself. */
  readonly task?: WorkspaceTask;
  /** Who checks the work while the card is in Checking. */
  readonly reviewerId?: string;
  readonly parent?: number;
  readonly children: ReadonlyArray<number>;
}

/** Stopped, but not for the user: cancelled by the manager, or marked still working by its member. */
export const restsInWorking = (
  task: Pick<WorkspaceTask, "status" | "cancelled" | "returned" | "unfinished">,
): boolean =>
  task.status === "stopped" &&
  task.returned !== true &&
  (task.cancelled === true || task.unfinished?.kind === "working");

const waitingInQueue = (task: WorkspaceTask) =>
  task.queue !== undefined && task.status === "queued";

/**
 * A card's stage from the tasks on it, oldest first. Work handed to a member new to the card by
 * someone who finished it is a review (Checking); handed back, it is Working again; a review that
 * ends without that leaves it Done. A cancelled run rests in Working; other stops need the user.
 */
function taskCardStage(tasks: ReadonlyArray<WorkspaceTask>): {
  readonly stage: CardStage;
  readonly reviewerId?: string;
} {
  const openIndex = tasks.findLastIndex(
    (task) => task.status === "running" || task.status === "queued",
  );
  if (openIndex === -1) {
    const last = tasks.at(-1);
    // Also a card taken back once, when someone else finished it later.
    if (last?.status === "completed") return { stage: "done" };
    // Taken back (team_task_return): it waits in To do for someone to hand it out.
    if (last?.returned === true) return { stage: "todo" };
    if (last !== undefined && restsInWorking(last)) return { stage: "working" };
    return { stage: "needs-you" };
  }
  const open = tasks[openIndex]!;
  if (waitingInQueue(open)) return { stage: "todo" };
  const earlier = tasks.slice(0, openIndex);
  const review =
    open.assignedBy !== undefined &&
    earlier.some((task) => task.agentId === open.assignedBy && task.status === "completed") &&
    !earlier.some((task) => task.agentId === open.agentId);
  if (review) return { stage: "checking", reviewerId: open.agentId };
  // Handed to a member (sent or about to be): To do is only the pool.
  return { stage: "working" };
}

/** A parent card stands where its least finished child does. */
const STAGE_ORDER: ReadonlyArray<CardStage> = ["needs-you", "checking", "working", "todo", "done"];

/** The cards on a team's board, by number, each with the stage the team chat moved it to. */
export function boardCards(
  state: Pick<AgentsWorkspaceState, "agents" | "tasks" | "cards">,
  groupId: string,
): ReadonlyMap<number, BoardCard> {
  const onCard = new Map<number, WorkspaceTask[]>();
  for (const task of state.tasks) {
    if (task.card === undefined || taskGroupId(state, task) !== groupId) continue;
    onCard.set(task.card, [...(onCard.get(task.card) ?? []), task]);
  }
  for (const [number, tasks] of onCard) onCard.set(number, [...cardWork(tasks)]);
  const children = new Map<number, number[]>();
  const addChild = (parent: number | undefined, child: number) => {
    if (parent === undefined || parent === child) return;
    const list = children.get(parent) ?? [];
    if (!list.includes(child)) list.push(child);
    children.set(parent, list);
  };
  for (const [number, tasks] of onCard) addChild(tasks[0]!.cardParent, number);
  const parents = (state.cards ?? []).filter((card) => card.groupId === groupId);
  for (const card of parents) addChild(card.parent, card.number);

  const out = new Map<number, BoardCard>();
  for (const [number, tasks] of onCard) {
    const { stage, reviewerId } = taskCardStage(tasks);
    out.set(number, {
      number,
      title: cardText(tasks[0]!),
      stage,
      task: tasks.at(-1)!,
      ...(reviewerId === undefined ? {} : { reviewerId }),
      ...(tasks[0]!.cardParent === undefined ? {} : { parent: tasks[0]!.cardParent }),
      children: children.get(number) ?? [],
    });
  }
  for (const card of parents) {
    const stages = (children.get(card.number) ?? []).flatMap((child) => {
      const stage = out.get(child)?.stage;
      return stage === undefined ? [] : [stage];
    });
    out.set(card.number, {
      number: card.number,
      title: card.title,
      stage: STAGE_ORDER.find((stage) => stages.includes(stage)) ?? "todo",
      ...(card.parent === undefined ? {} : { parent: card.parent }),
      children: children.get(card.number) ?? [],
    });
  }
  return out;
}

/** A card's own words, without the `card #N:` it was handed with. */
export function cardText(task: WorkspaceTask): string {
  return (task.cardText ?? task.title).replace(/^\s*card\s*#\d+\s*:?\s*/i, "").trim();
}

/**
 * Hand-offs that name a card (`card #N`) that nobody is on take it. A card waiting in the pool
 * leaves it, so the queue never hands it out again; a card whose member stopped, failed or was
 * returned (team_task_return) is taken over, with the work so far. Either way the member gets
 * the card's own text before the hand-off's words, and the task stays on the card.
 */
export function takePoolCards(
  state: Pick<AgentsWorkspaceState, "agents" | "tasks">,
  assigned: ReadonlyArray<WorkspaceTask>,
  groupId: string,
): {
  /** The waiting tasks that left the pool, and the hand-off that took each one's place. */
  readonly taken: ReadonlyMap<string, string>;
  readonly assigned: ReadonlyArray<WorkspaceTask>;
} {
  const { tasks } = state;
  const taken = new Map<string, string>();
  // Card numbers are counted per team: only this team's members' tasks are on its cards.
  const memberIds = new Set(
    state.agents.filter((agent) => agent.groupId === groupId).map((agent) => agent.id),
  );
  const out = assigned.map((task) => {
    const number = cardReference(task.title);
    if (number === null) return task;
    const entry = tasks.find(
      (candidate) =>
        !taken.has(candidate.id) &&
        waitingInQueue(candidate) &&
        candidate.queue?.groupId === groupId &&
        candidate.card === number,
    );
    if (entry !== undefined) {
      taken.set(entry.id, task.id);
      return {
        ...task,
        // The member's own task text, read by its model: not UI copy.
        title: [`card #${number}: ${cardText(entry)}`, workSoFarText(entry), task.title.trim()]
          .filter((part) => part !== "")
          .join("\n\n"),
        cardText: cardText(entry),
        card: number,
        ...(entry.supersedes === undefined ? {} : { supersedes: entry.supersedes }),
        ...(entry.cardParent === undefined ? {} : { cardParent: entry.cardParent }),
      };
    }
    // A card handed to a member before: taken over only when nobody is on it any more.
    const onCard = cardWork(
      tasks.filter(
        (candidate) =>
          candidate.card === number &&
          !waitingInQueue(candidate) &&
          memberIds.has(candidate.agentId),
      ),
    );
    const latest = onCard.at(-1);
    const first = onCard[0];
    if (
      latest === undefined ||
      first === undefined ||
      (latest.status !== "stopped" && latest.status !== "failed")
    ) {
      return task;
    }
    return {
      ...task,
      // The member's own task text, read by its model: not UI copy.
      title: [
        `card #${number}: ${latest.cardText ?? cardText(first)}`,
        workSoFarText(latest),
        task.title.trim(),
      ]
        .filter((part) => part !== "")
        .join("\n\n"),
      cardText: latest.cardText ?? cardText(first),
      card: number,
      supersedes: latest.id,
      ...(first.cardParent === undefined ? {} : { cardParent: first.cardParent }),
    };
  });
  return { taken, assigned: out };
}
