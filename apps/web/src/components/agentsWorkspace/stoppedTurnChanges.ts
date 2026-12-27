import { applyQueueOps, type QueueOp } from "./taskQueue";
import { applyRuleChanges, type TeamRuleChange } from "./teamUserRules";
import type { AgentsWorkspaceState, WorkspaceGroupRequest } from "./types";

/**
 * Applies what a turn already settled before it was stopped or lost: cards it removed and rules it
 * changed. The server had answered those calls, so the agent counts them as done and does not
 * repeat them when it continues. What would start work (hand-offs, new cards) stops with the turn.
 */
export function keepStoppedTurnChanges(
  state: AgentsWorkspaceState,
  input: {
    readonly request: Pick<WorkspaceGroupRequest, "groupId" | "agentId">;
    readonly removals: ReadonlyArray<QueueOp>;
    readonly rules: ReadonlyArray<TeamRuleChange>;
    readonly at: string;
    readonly newId: () => string;
  },
): AgentsWorkspaceState {
  const { groupId, agentId } = input.request;
  const group = state.groups.find((candidate) => candidate.id === groupId);
  let next = state;
  if (input.removals.length > 0 && group?.deputyId === agentId) {
    const { tasks, notes } = applyQueueOps(state, {
      groupId,
      managerId: agentId,
      ops: input.removals,
      at: input.at,
      newId: input.newId,
      depth: 1,
    });
    next = {
      ...state,
      tasks,
      messages: {
        ...state.messages,
        [groupId]: [
          ...(state.messages[groupId] ?? []),
          ...notes.map((text) => ({
            id: input.newId(),
            role: "system" as const,
            text,
            at: input.at,
            visibility: "group" as const,
          })),
        ],
      },
    };
  }
  return applyRuleChanges(next, {
    groupId,
    agentId,
    changes: input.rules,
    at: input.at,
    newId: input.newId,
  });
}
