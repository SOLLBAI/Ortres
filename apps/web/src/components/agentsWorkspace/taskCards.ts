import { cardReference } from "@ortres/shared/teamWork";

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
 * Gives every team task a stable card number (`#N`) on its team's board, counted per team and
 * never reused. A retry or take-over (`supersedes`) keeps the card of the task it takes over, so
 * the board shows one card with a new assignee. A task handed on from another (`parentTaskId`)
 * is a child of that task's card; tasks handed out together with a shared brief (`cardBatch`)
 * are children of one parent card for the brief, such as five members each building a variant
 * of one UI. Work that names a card of its team (`card #5`) goes on that card. Idempotent: a state whose tasks all have cards comes back unchanged.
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
