import type { AgentsWorkspaceState, WorkspaceAgent, WorkspaceGroup } from "./types";

/**
 * Applies a manager's server writes to the open workspace after its turn ends. The manager owns
 * the graph, task plans and approvals, while the browser owns live statuses and messages, so the
 * merge takes each field from whoever owns it instead of replacing the whole document.
 */
export function mergeTeamWorkspaceFromServer(
  local: AgentsWorkspaceState,
  remote: AgentsWorkspaceState,
): AgentsWorkspaceState {
  const localAgents = new Map(local.agents.map((agent) => [agent.id, agent]));
  const mergedAgents: WorkspaceAgent[] = remote.agents.map((remoteAgent) => {
    const current = localAgents.get(remoteAgent.id);
    if (current === undefined) return remoteAgent;
    return {
      ...current,
      role: remoteAgent.role,
      instructions: remoteAgent.instructions,
      parentId: remoteAgent.parentId,
      x: remoteAgent.x,
      y: remoteAgent.y,
    };
  });
  const remoteIds = new Set(mergedAgents.map((agent) => agent.id));
  for (const agent of local.agents) {
    if (!remoteIds.has(agent.id)) mergedAgents.push(agent);
  }

  const localGroups = new Map(local.groups.map((group) => [group.id, group]));
  const mergedGroups: WorkspaceGroup[] = remote.groups.map((remoteGroup) => {
    const current = localGroups.get(remoteGroup.id);
    return current === undefined
      ? remoteGroup
      : {
          ...current,
          name: remoteGroup.name,
          ...(remoteGroup.description === undefined
            ? {}
            : { description: remoteGroup.description }),
          ...(remoteGroup.requireApproval === undefined
            ? {}
            : { requireApproval: remoteGroup.requireApproval }),
        };
  });
  const remoteGroupIds = new Set(mergedGroups.map((group) => group.id));
  for (const group of local.groups) {
    if (!remoteGroupIds.has(group.id)) mergedGroups.push(group);
  }

  // A task the manager created appears; a task the browser is running keeps its live progress.
  const localTaskIds = new Set(local.tasks.map((task) => task.id));
  const tasks = [...local.tasks, ...remote.tasks.filter((task) => !localTaskIds.has(task.id))];

  return {
    ...local,
    agents: mergedAgents,
    edges: remote.edges,
    groups: mergedGroups,
    tasks,
    proposals: remote.proposals ?? [],
    updatedAt: remote.updatedAt,
  };
}

/** Applies a workflow proposal the user approved, as the manager's apply would have. */
export function applyWorkflowProposal(
  state: AgentsWorkspaceState,
  proposal: {
    readonly edges: AgentsWorkspaceState["edges"];
    readonly agents: ReadonlyArray<{
      readonly id: string;
      readonly parentId: string | null;
      readonly instructions?: string;
      readonly x: number;
      readonly y: number;
    }>;
  },
): AgentsWorkspaceState {
  const patch = new Map(proposal.agents.map((agent) => [agent.id, agent]));
  const teamIds = new Set([
    ...proposal.agents.map((agent) => agent.id),
    ...proposal.edges.flatMap((edge) => [edge.source, edge.target]),
  ]);
  return {
    ...state,
    agents: state.agents.map((agent) => {
      const next = patch.get(agent.id);
      if (next === undefined) return agent;
      return {
        ...agent,
        parentId: next.parentId,
        ...(next.instructions === undefined ? {} : { instructions: next.instructions }),
        x: next.x,
        y: next.y,
      };
    }),
    edges: [
      ...state.edges.filter((edge) => !(teamIds.has(edge.source) && teamIds.has(edge.target))),
      ...proposal.edges,
    ],
  };
}

/** Adds an approved task plan to the team's list, keeping any task that already exists. */
export function applyTaskPlanProposal(
  state: AgentsWorkspaceState,
  tasks: AgentsWorkspaceState["tasks"],
): AgentsWorkspaceState {
  const known = new Set(state.tasks.map((task) => task.id));
  return {
    ...state,
    tasks: [...state.tasks, ...tasks.filter((task) => !known.has(task.id))],
  };
}
