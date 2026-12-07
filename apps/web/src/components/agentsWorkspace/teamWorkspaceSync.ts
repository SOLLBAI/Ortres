import type { AgentsWorkspaceState, WorkspaceAgent, WorkspaceGroup } from "./types";

/**
 * Whether a team manager's turn is running. Only its MCP tools (task plans, workflow apply)
 * write the server's copy during a turn, so a browser save must merge with that copy first.
 */
export function managerTurnRunning(
  state: Pick<AgentsWorkspaceState, "groups" | "groupRequests">,
): boolean {
  return (state.groupRequests ?? []).some(
    (request) =>
      request.status === "running" &&
      state.groups.some(
        (group) =>
          group.id === request.groupId &&
          (group.deputyId === request.agentId || group.leaderId === request.agentId),
      ),
  );
}

/**
 * The server's reply to the first read. "failed" covers both a rejected read and a document this
 * client cannot parse; neither may be replaced by a browser copy.
 */
export type FirstServerRead =
  | { readonly status: "failed" }
  | { readonly status: "empty" }
  | { readonly status: "ok"; readonly state: AgentsWorkspaceState };

/**
 * Picks the workspace to open with on the first load. The server copy is the source of truth, so
 * a browser with no local copy, a stale copy or an old-format document never overwrites it; only
 * a local copy holding unconfirmed edits may win, and then it is uploaded rather than replaced.
 */
export function resolveWorkspaceOnLoad(
  local: { readonly state: AgentsWorkspaceState; readonly pendingLocalEdits: boolean },
  server: FirstServerRead,
): { readonly state: AgentsWorkspaceState; readonly savingEnabled: boolean } {
  if (server.status === "failed") return { state: local.state, savingEnabled: false };
  if (server.status === "empty") return { state: local.state, savingEnabled: true };
  return {
    state: local.pendingLocalEdits ? local.state : server.state,
    savingEnabled: true,
  };
}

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
