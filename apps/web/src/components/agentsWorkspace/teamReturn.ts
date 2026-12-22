import { msg } from "gt-react";

import type { SessionTurnView } from "./groupChat";
import { isWaitingInQueue } from "./taskQueue";
import type { TeamCancel } from "./teamCancel";
import type { AgentsWorkspaceState, WorkspaceMessage, WorkspaceTask } from "./types";

/** The reason a member's run shows when the user took its card back. */
export const TEAM_CARD_RETURNED_REASON = "The user took this card back to To do.";

/** A manager's team_task_return call: board cards to take back to To do, and why. */
export interface TeamReturn {
  readonly cards: ReadonlyArray<number>;
  readonly reason: string;
}

// Harnesses name MCP tools differently: "t3-code.team_task_return",
// "mcp__t3-code__team_task_return", and Kilo's "t3-code_team_task_return".
export const RETURN_TOOL = /(?:^|\.|__|t3-code_)team_task_return$/i;

/** The team_task_return calls the server accepted in the run, in order. */
export function runReturns(view: SessionTurnView, runId: string): ReadonlyArray<TeamReturn> {
  return (view.turnItems ?? []).flatMap((item): ReadonlyArray<TeamReturn> => {
    if (item.runId !== runId || item.type !== "dynamic_tool" || item.status === "failed") return [];
    if (!RETURN_TOOL.test(item.toolName ?? "")) return [];
    const input = (item.input ?? {}) as { readonly cards?: unknown; readonly reason?: unknown };
    const cards = Array.isArray(input.cards)
      ? input.cards.filter(
          (card): card is number => typeof card === "number" && Number.isInteger(card) && card > 0,
        )
      : [];
    const reason = typeof input.reason === "string" ? input.reason.trim() : "";
    return cards.length === 0 ? [] : [{ cards, reason }];
  });
}

/** The member task on a team's card nobody took over yet: the one holding it now. */
function holderOf(
  state: Pick<AgentsWorkspaceState, "agents" | "tasks">,
  groupId: string,
  card: number,
): WorkspaceTask | undefined {
  const memberIds = new Set(
    state.agents.filter((agent) => agent.groupId === groupId).map((agent) => agent.id),
  );
  return state.tasks.findLast(
    (task) => task.card === card && !isWaitingInQueue(task) && memberIds.has(task.agentId),
  );
}

/**
 * Takes board cards back to To do (team_task_return, or the user's Return): each card's task is
 * marked returned, so the board shows the card in To do with nobody on it and the queue does not
 * hold its member as stopped. A member still running on a card is stopped like team_cancel, so
 * its work so far is kept; `cancels` are those runs, for applyTeamCancels.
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
  const returned = new Map<string, string>();
  const cancels: Array<TeamCancel> = [];
  const notes: Array<WorkspaceMessage> = [];
  for (const entry of input.returns) {
    for (const card of entry.cards) {
      const holder = holderOf(state, input.groupId, card);
      if (holder === undefined || holder.returned === true || returned.has(holder.id)) continue;
      if (holder.status === "completed") continue;
      returned.set(holder.id, entry.reason);
      const member = state.agents.find((agent) => agent.id === holder.agentId);
      if ((holder.status === "running" || holder.status === "queued") && member !== undefined) {
        cancels.push({ members: [member.name], reason: entry.reason });
      }
      const name = member?.name ?? "";
      notes.push({
        id: input.newId(),
        role: "system",
        text:
          input.by === null
            ? msg("You took card #{card} back from @{name}; it waits in To do.", { card, name })
            : entry.reason === ""
              ? msg("@{by} took card #{card} back from @{name}; it waits in To do.", {
                  by: input.by,
                  card,
                  name,
                })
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
    state: {
      ...state,
      tasks: state.tasks.map((task) =>
        returned.has(task.id)
          ? {
              ...task,
              returned: true,
              // A run that already ended is stopped now; a running one stops with team_cancel.
              ...(task.status === "failed" ? { status: "stopped" as const } : {}),
            }
          : task,
      ),
      messages: {
        ...state.messages,
        [input.groupId]: [...(state.messages[input.groupId] ?? []), ...notes],
      },
      updatedAt: input.at,
    },
    cancels,
  };
}
