import type {
  AgentsWorkspaceState,
  WorkspaceAgent,
  WorkspaceGroup,
  WorkspaceGroupRequest,
  WorkspaceMessage,
  WorkspaceTask,
} from "./types";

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
 * The copy to open with: the server's, unless this browser saved a newer one that never reached
 * it (the app closed mid-save, or the server was unreachable), so reopening never rolls back.
 */
export function newerWorkspace(
  local: AgentsWorkspaceState,
  remote: AgentsWorkspaceState,
): AgentsWorkspaceState {
  const localAt = Date.parse(local.updatedAt);
  const remoteAt = Date.parse(remote.updatedAt);
  return Number.isFinite(localAt) && Number.isFinite(remoteAt) && localAt > remoteAt
    ? local
    : remote;
}

function messageTime(message: WorkspaceMessage): number {
  const at = Date.parse(message.at);
  return Number.isFinite(at) ? at : 0;
}

/** Every message either side holds, once, oldest first: two tabs never drop each other's chat. */
function mergeMessageLists(
  local: ReadonlyArray<WorkspaceMessage>,
  remote: ReadonlyArray<WorkspaceMessage>,
): ReadonlyArray<WorkspaceMessage> {
  const remoteIds = new Set(remote.map((message) => message.id));
  const all = [...remote, ...local.filter((message) => !remoteIds.has(message.id))];
  return all.sort((left, right) => messageTime(left) - messageTime(right));
}

function mergeMessages(
  local: AgentsWorkspaceState["messages"],
  remote: AgentsWorkspaceState["messages"],
): AgentsWorkspaceState["messages"] {
  const merged: Record<string, ReadonlyArray<WorkspaceMessage>> = {};
  for (const conversationId of new Set([...Object.keys(remote), ...Object.keys(local)])) {
    merged[conversationId] = mergeMessageLists(
      local[conversationId] ?? [],
      remote[conversationId] ?? [],
    );
  }
  return merged;
}

const REQUEST_STATUS_RANK: Record<WorkspaceGroupRequest["status"], number> = {
  running: 0,
  failed: 1,
  done: 2,
};

const TASK_STATUS_RANK: Record<WorkspaceTask["status"], number> = {
  queued: 0,
  running: 1,
  failed: 2,
  stopped: 2,
  completed: 3,
};

/** Requests either side holds; a terminal state (done or failed) beats a stale running one. */
function mergeGroupRequests(
  local: ReadonlyArray<WorkspaceGroupRequest> | undefined,
  remote: ReadonlyArray<WorkspaceGroupRequest> | undefined,
): ReadonlyArray<WorkspaceGroupRequest> | undefined {
  if (local === undefined && remote === undefined) return undefined;
  const localById = new Map((local ?? []).map((request) => [request.id, request]));
  const remoteById = new Map((remote ?? []).map((request) => [request.id, request]));
  const merged: WorkspaceGroupRequest[] = [];
  for (const id of new Set([...remoteById.keys(), ...localById.keys()])) {
    const current = localById.get(id);
    const incoming = remoteById.get(id);
    if (current === undefined) {
      if (incoming !== undefined) merged.push(incoming);
    } else if (incoming === undefined) {
      merged.push(current);
    } else {
      merged.push(
        REQUEST_STATUS_RANK[incoming.status] > REQUEST_STATUS_RANK[current.status]
          ? incoming
          : current,
      );
    }
  }
  return merged;
}

/** Tasks either side holds; a completed task beats a running copy, a running one beats queued. */
function mergeTasks(
  local: ReadonlyArray<WorkspaceTask>,
  remote: ReadonlyArray<WorkspaceTask>,
): ReadonlyArray<WorkspaceTask> {
  const localById = new Map(local.map((task) => [task.id, task]));
  const remoteById = new Map(remote.map((task) => [task.id, task]));
  const merged: WorkspaceTask[] = [];
  for (const id of new Set([...localById.keys(), ...remoteById.keys()])) {
    const current = localById.get(id);
    const incoming = remoteById.get(id);
    if (current === undefined) {
      if (incoming !== undefined) merged.push(incoming);
    } else if (incoming === undefined) {
      merged.push(current);
    } else {
      merged.push(
        TASK_STATUS_RANK[incoming.status] > TASK_STATUS_RANK[current.status] ? incoming : current,
      );
    }
  }
  return merged;
}

/**
 * Merges the server document into the open workspace. The manager owns the graph and approvals,
 * the browser owns live statuses; chat, requests and tasks are unioned so a stale save drops
 * neither client's answer or edit.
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

  const remoteProposalIds = new Set((remote.proposals ?? []).map((proposal) => proposal.id));
  const proposals = [
    ...(remote.proposals ?? []),
    ...(local.proposals ?? []).filter((proposal) => !remoteProposalIds.has(proposal.id)),
  ];

  const groupRequests = mergeGroupRequests(local.groupRequests, remote.groupRequests);
  return {
    ...local,
    agents: mergedAgents,
    edges: remote.edges,
    groups: mergedGroups,
    tasks: mergeTasks(local.tasks, remote.tasks),
    messages: mergeMessages(local.messages, remote.messages),
    ...(groupRequests === undefined ? {} : { groupRequests }),
    proposals,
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
