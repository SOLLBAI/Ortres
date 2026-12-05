import type { AgentsWorkspaceState, EdgeCondition, EdgeKind, WorkspaceEdge } from "./types";
import { teamWorkflowLockReasonForGroup } from "./workflowLock";
import { newId, nowIso } from "./workspaceData";

/** The team an edge belongs to, read from either endpoint. */
function edgeTeamId(
  state: Pick<AgentsWorkspaceState, "agents">,
  edge: Pick<WorkspaceEdge, "source" | "target">,
): string | null {
  for (const id of [edge.source, edge.target]) {
    const groupId = state.agents.find((agent) => agent.id === id)?.groupId;
    if (groupId != null) return groupId;
  }
  return null;
}

function locked(
  state: Pick<AgentsWorkspaceState, "agents" | "tasks">,
  groupId: string | null,
): boolean {
  return groupId !== null && teamWorkflowLockReasonForGroup(state, groupId) !== null;
}

/**
 * Adds a link between two agents unless their team is working. These shared mutations are the
 * last line of defence: an open designer or a stale caller cannot edit a live workflow either.
 */
export function addWorkflowEdgeToState(
  state: AgentsWorkspaceState,
  input: {
    readonly source: string;
    readonly target: string;
    readonly kind: EdgeKind;
    readonly condition: EdgeCondition;
    readonly id?: string;
  },
): AgentsWorkspaceState {
  if (input.source === input.target) return state;
  if (locked(state, edgeTeamId(state, input))) return state;
  if (
    state.edges.some(
      (edge) =>
        edge.source === input.source && edge.target === input.target && edge.kind === input.kind,
    )
  ) {
    return state;
  }
  return {
    ...state,
    edges: [
      ...state.edges,
      {
        id: input.id ?? newId(),
        source: input.source,
        target: input.target,
        kind: input.kind,
        condition: input.condition,
      },
    ],
    updatedAt: nowIso(),
  };
}

/** Changes one link unless its team is working. */
export function updateWorkflowEdgeInState(
  state: AgentsWorkspaceState,
  id: string,
  patch: Partial<WorkspaceEdge>,
): AgentsWorkspaceState {
  const edge = state.edges.find((candidate) => candidate.id === id);
  if (edge === undefined) return state;
  if (locked(state, edgeTeamId(state, edge))) return state;
  return {
    ...state,
    edges: state.edges.map((candidate) =>
      candidate.id === id ? { ...candidate, ...patch } : candidate,
    ),
    updatedAt: nowIso(),
  };
}

/** Removes one link unless its team is working. */
export function removeWorkflowEdgeFromState(
  state: AgentsWorkspaceState,
  id: string,
): AgentsWorkspaceState {
  const edge = state.edges.find((candidate) => candidate.id === id);
  if (edge === undefined) return state;
  if (locked(state, edgeTeamId(state, edge))) return state;
  return {
    ...state,
    edges: state.edges.filter((candidate) => candidate.id !== id),
    updatedAt: nowIso(),
  };
}
