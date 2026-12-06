/**
 * The workflow designer edits a team live. To offer Save / Cancel, the page keeps a snapshot of
 * that team's workflow taken when the designer opened: its members, where they sit, and the
 * links between them. Other teams are never touched.
 */

import type { AgentsWorkspaceState, WorkspaceAgent, WorkspaceEdge } from "./types";

export interface WorkflowSnapshot {
  readonly groupId: string;
  readonly agents: ReadonlyArray<WorkspaceAgent>;
  readonly edges: ReadonlyArray<WorkspaceEdge>;
}

function teamPart(state: Pick<AgentsWorkspaceState, "agents" | "edges">, groupId: string) {
  const agents = state.agents.filter((agent) => agent.groupId === groupId);
  const ids = new Set(agents.map((agent) => agent.id));
  // The designer owns the team's internal workflow; a link that crosses into another team is
  // that team's edge too, so it is neither shown, snapshotted, changed nor restored here.
  const edges = state.edges.filter((edge) => ids.has(edge.source) && ids.has(edge.target));
  return { agents, edges };
}

export function workflowSnapshot(state: AgentsWorkspaceState, groupId: string): WorkflowSnapshot {
  return { groupId, ...teamPart(state, groupId) };
}

/**
 * Removes the open team's links that touch a selected member. Links to another team, and the
 * other team's own links, are outside this designer's scope and stay.
 */
export function unlinkWorkflowSelection(
  state: AgentsWorkspaceState,
  groupId: string,
  selectedIds: ReadonlySet<string>,
): AgentsWorkspaceState {
  const teamIds = new Set(
    state.agents.filter((agent) => agent.groupId === groupId).map((agent) => agent.id),
  );
  if (![...selectedIds].some((id) => teamIds.has(id))) return state;
  return {
    ...state,
    edges: state.edges.filter((edge) => {
      const internal = teamIds.has(edge.source) && teamIds.has(edge.target);
      const touchesSelection = selectedIds.has(edge.source) || selectedIds.has(edge.target);
      return !(internal && touchesSelection);
    }),
    updatedAt: new Date().toISOString(),
  };
}

/** What the designer can change: who is in the team, where they sit, how they are linked. */
function workflowShape(input: Pick<WorkflowSnapshot, "agents" | "edges">): string {
  return JSON.stringify({
    agents: input.agents.map((agent) => [
      agent.id,
      agent.name,
      agent.role,
      agent.parentId,
      Math.round(agent.x),
      Math.round(agent.y),
    ]),
    edges: input.edges.map((edge) => [
      edge.id,
      edge.source,
      edge.target,
      edge.kind,
      edge.condition,
      edge.maxLoops ?? null,
    ]),
  });
}

/** Whether the team's workflow differs from the snapshot taken when the designer opened. */
export function workflowChanged(snapshot: WorkflowSnapshot, state: AgentsWorkspaceState): boolean {
  return workflowShape(snapshot) !== workflowShape(teamPart(state, snapshot.groupId));
}

/**
 * Puts the team's workflow back as it was when the designer opened: members it added are
 * dropped and links return. Members keep what happened to them meanwhile (their session, status
 * and progress), so a running request is not lost.
 */
export function restoreWorkflow(
  state: AgentsWorkspaceState,
  snapshot: WorkflowSnapshot,
): AgentsWorkspaceState {
  const before = new Map(snapshot.agents.map((agent) => [agent.id, agent]));
  const now = teamPart(state, snapshot.groupId);
  const nowIds = new Set(now.agents.map((agent) => agent.id));
  const added = new Set([...nowIds].filter((id) => !before.has(id)));
  const agents = state.agents
    .filter((agent) => !added.has(agent.id))
    .map((agent) => {
      const old = before.get(agent.id);
      return old === undefined
        ? agent
        : { ...agent, name: old.name, role: old.role, parentId: old.parentId, x: old.x, y: old.y };
    });
  const teamEdgeIds = new Set(now.edges.map((edge) => edge.id));
  return {
    ...state,
    agents,
    edges: [...state.edges.filter((edge) => !teamEdgeIds.has(edge.id)), ...snapshot.edges],
    updatedAt: new Date().toISOString(),
  };
}
