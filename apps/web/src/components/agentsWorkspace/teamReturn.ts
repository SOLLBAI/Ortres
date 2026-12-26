import { cardHolders } from "@ortres/shared/teamWork";
import { msg } from "gt-react";

import type { SessionTurnView } from "./groupChat";
import { cardText } from "./taskCards";
import { isAnyMember, isWaitingInQueue, placeInQueue } from "./taskQueue";
import type { TeamCancel } from "./teamCancel";
import { boardTasks } from "./teamTaskBoard";
import { teamToolPattern } from "./teamToolName";
import type { AgentsWorkspaceState, WorkspaceMessage, WorkspaceTask } from "./types";

/** The reason a member's run shows when the user took its card back. */
export const TEAM_CARD_RETURNED_REASON = "The user took this card back to To do.";

/** A team_task_return call: board cards to take back to To do, why, and how they wait there. */
export interface TeamReturn {
  readonly cards: ReadonlyArray<number>;
  readonly reason: string;
  /** The card's new text, when the call takes back one card. */
  readonly task?: string;
  /** Who the queue gives them to next by itself; left out, they wait to be handed out. */
  readonly to?: ReadonlyArray<string>;
  /** The first card's place in To do, from 1; left out, the end of the queue. */
  readonly position?: number;
}

export const RETURN_TOOL = teamToolPattern("team_task_return");

/** The team_task_return calls the server accepted in the run, in order. */
export function runReturns(view: SessionTurnView, runId: string): ReadonlyArray<TeamReturn> {
  return (view.turnItems ?? []).flatMap((item): ReadonlyArray<TeamReturn> => {
    if (item.runId !== runId || item.type !== "dynamic_tool" || item.status === "failed") return [];
    if (!RETURN_TOOL.test(item.toolName ?? "")) return [];
    const input = (item.input ?? {}) as {
      readonly cards?: unknown;
      readonly reason?: unknown;
      readonly task?: unknown;
      readonly to?: unknown;
      readonly position?: unknown;
    };
    const cards = Array.isArray(input.cards)
      ? input.cards.filter(
          (card): card is number => typeof card === "number" && Number.isInteger(card) && card > 0,
        )
      : [];
    const reason = typeof input.reason === "string" ? input.reason.trim() : "";
    const task = typeof input.task === "string" ? input.task.trim() : "";
    const to = Array.isArray(input.to)
      ? input.to.filter((name): name is string => typeof name === "string" && name.trim() !== "")
      : [];
    return cards.length === 0
      ? []
      : [
          {
            cards,
            reason,
            ...(task === "" || cards.length > 1 ? {} : { task }),
            ...(to.length === 0 ? {} : { to }),
            ...(typeof input.position === "number" ? { position: input.position } : {}),
          },
        ];
  });
}

const plainName = (name: string) => name.trim().replace(/^@/, "").trim().toLowerCase();

/**
 * The member task that holds a team's card now: the one running, else the one the board shows
 * (boardTasks). A member's later answer about the card, handed out by nobody, does not hold it.
 */
function holderOf(
  state: Pick<AgentsWorkspaceState, "agents" | "groups" | "tasks">,
  groupId: string,
  card: number,
): WorkspaceTask | undefined {
  const memberIds = new Set(
    state.agents.filter((agent) => agent.groupId === groupId).map((agent) => agent.id),
  );
  const onCard = cardHolders(
    state.tasks.filter(
      (task) => task.card === card && !isWaitingInQueue(task) && memberIds.has(task.agentId),
    ),
    state.groups.find((group) => group.id === groupId)?.deputyId,
  );
  return (
    onCard.findLast((task) => task.status === "running") ??
    boardTasks(onCard).at(-1) ??
    onCard.at(-1)
  );
}

/**
 * Puts every card whose taken-back run has really ended into To do. A run that finished before the
 * stop reached it stays Done. Runs on every state change, in every window: the waiting card's id
 * comes from the task it replaces, so two windows make the same one.
 */
export function arriveReturnedCards<
  S extends Pick<AgentsWorkspaceState, "agents" | "groups" | "tasks">,
>(state: S): S {
  const ended = state.tasks.filter(
    (task) => task.returning !== undefined && task.status !== "running" && task.status !== "queued",
  );
  if (ended.length === 0) return state;
  let tasks = state.tasks.map((task): WorkspaceTask => {
    if (!ended.includes(task)) return task;
    const { returning: _returning, ...rest } = task;
    return task.status === "completed" ? rest : { ...rest, returned: true, status: "stopped" };
  });
  for (const holder of ended) {
    const { returning } = holder;
    const groupId = state.agents.find((agent) => agent.id === holder.agentId)?.groupId;
    const managerId = state.groups.find((group) => group.id === groupId)?.deputyId;
    const id = `${holder.id}:todo`;
    if (
      returning === undefined ||
      holder.status === "completed" ||
      groupId == null ||
      managerId == null ||
      tasks.some((task) => task.id === id)
    ) {
      continue;
    }
    const waiting = tasks.filter(
      (task) => isWaitingInQueue(task) && task.queue?.groupId === groupId,
    );
    const oldKey = holder.queue?.key;
    const key =
      oldKey !== undefined && !waiting.some((task) => task.queue?.key === oldKey)
        ? oldKey
        : `card-${holder.card ?? holder.id}`;
    tasks.push({
      id,
      agentId: managerId,
      title: returning.task ?? cardText(holder),
      status: "queued",
      progress: 0,
      startedAt: holder.finishedAt ?? holder.startedAt,
      finishedAt: null,
      result: "",
      assignedBy: managerId,
      supersedes: holder.id,
      ...(holder.card === undefined ? {} : { card: holder.card }),
      ...(holder.cardParent === undefined ? {} : { cardParent: holder.cardParent }),
      ...(holder.depth === undefined ? {} : { depth: holder.depth }),
      ...(holder.parentTaskId === undefined ? {} : { parentTaskId: holder.parentTaskId }),
      ...(holder.worktree === undefined ? {} : { worktree: holder.worktree }),
      ...(holder.workSoFar === undefined ? {} : { workSoFar: holder.workSoFar }),
      queue: {
        groupId,
        key,
        ...(returning.manual === true ? { manual: true } : {}),
        ...(returning.pool === undefined ? {} : { pool: returning.pool }),
        ...(holder.queue?.review === true ? { review: true } : {}),
      },
    });
    tasks = placeInQueue(tasks, groupId, id, returning.position ?? waiting.length + 1);
  }
  return { ...state, tasks };
}

/**
 * Takes board cards back to To do (team_task_return, or the user's Return). A member still
 * running on a card is stopped like team_cancel (`cancels`, for applyTeamCancels): the card stays
 * in Working until that run has ended, and only then goes to To do (arriveReturnedCards).
 */
export function returnTeamCards(
  state: AgentsWorkspaceState,
  input: {
    readonly groupId: string;
    readonly returns: ReadonlyArray<TeamReturn>;
    /** Who took them back, for the team chat's note: a member's name, or null for the user. */
    readonly by: string | null;
    readonly at: string;
    readonly newId: () => string;
  },
): { readonly state: AgentsWorkspaceState; readonly cancels: ReadonlyArray<TeamCancel> } {
  const returned = new Map<string, NonNullable<WorkspaceTask["returning"]>>();
  const cancels: Array<TeamCancel> = [];
  const notes: Array<WorkspaceMessage> = [];
  const members = state.agents.filter((agent) => agent.groupId === input.groupId);
  const working = new Set(
    (state.groupRequests ?? []).flatMap((request) =>
      request.status === "running" ? [request.agentId] : [],
    ),
  );
  /** Its member is on it now; a hand-off that never got a run has nothing to wait for. */
  const isRunning = (task: WorkspaceTask) => task.status === "running" && working.has(task.agentId);
  for (const entry of input.returns) {
    const pool = members.flatMap((member) =>
      (entry.to ?? []).some((name) => plainName(name) === plainName(member.name))
        ? [member.id]
        : [],
    );
    const auto = pool.length > 0 || (entry.to ?? []).some(isAnyMember);
    for (const [index, card] of entry.cards.entries()) {
      const holder = holderOf(state, input.groupId, card);
      if (holder === undefined || holder.returned === true || returned.has(holder.id)) continue;
      if (holder.status === "completed") continue;
      returned.set(holder.id, {
        ...(entry.task === undefined ? {} : { task: entry.task }),
        ...(pool.length === 0 ? {} : { pool }),
        ...(auto ? {} : { manual: true }),
        ...(entry.position === undefined ? {} : { position: entry.position + index }),
      });
      const member = state.agents.find((agent) => agent.id === holder.agentId);
      const running = isRunning(holder);
      if (running && member !== undefined) {
        cancels.push({ members: [member.name], reason: entry.reason, quiet: true });
      }
      const name = member?.name ?? "";
      notes.push({
        id: input.newId(),
        role: "system",
        text:
          input.by === null
            ? running
              ? msg(
                  "You took card #{card} back from @{name}. It goes to To do once the run stops.",
                  {
                    card,
                    name,
                  },
                )
              : msg("You took card #{card} back from @{name}; it waits in To do.", { card, name })
            : running
              ? msg(
                  "@{by} took card #{card} back from @{name}. It goes to To do once the run stops: {reason}",
                  { by: input.by, card, name, reason: entry.reason },
                )
              : msg("@{by} took card #{card} back from @{name}; it waits in To do: {reason}", {
                  by: input.by,
                  card,
                  name,
                  reason: entry.reason,
                }),
        at: input.at,
        visibility: "group",
      });
    }
  }
  if (returned.size === 0) return { state, cancels: [] };
  return {
    state: arriveReturnedCards({
      ...state,
      tasks: state.tasks.map((task) => {
        const returning = returned.get(task.id);
        if (returning === undefined) return task;
        return isRunning(task)
          ? { ...task, returning }
          : { ...task, returning, status: "stopped" as const };
      }),
      messages: {
        ...state.messages,
        [input.groupId]: [...(state.messages[input.groupId] ?? []), ...notes],
      },
      updatedAt: input.at,
    }),
    cancels,
  };
}
