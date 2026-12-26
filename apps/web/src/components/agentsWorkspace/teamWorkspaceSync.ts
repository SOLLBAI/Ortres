import { isWaitingInQueue } from "./taskQueue";
import type {
  AgentsWorkspaceState,
  WorkspaceAgent,
  WorkspaceGroup,
  WorkspaceProposal,
  WorkspaceTask,
  WorkspaceTombstones,
} from "./types";

const uniqueIds = (ids: ReadonlyArray<string> | undefined): ReadonlyArray<string> => [
  ...new Set(ids ?? []),
];

function mergeIds(
  left: ReadonlyArray<string> | undefined,
  right: ReadonlyArray<string> | undefined,
): ReadonlyArray<string> {
  return uniqueIds([...(left ?? []), ...(right ?? [])]);
}

function cleanTombstones(tombstones: {
  agents: ReadonlyArray<string>;
  groups: ReadonlyArray<string>;
  edges: ReadonlyArray<string>;
  proposals: ReadonlyArray<string>;
}): WorkspaceTombstones | undefined {
  if (
    tombstones.agents.length === 0 &&
    tombstones.groups.length === 0 &&
    tombstones.edges.length === 0 &&
    tombstones.proposals.length === 0
  ) {
    return undefined;
  }
  return {
    ...(tombstones.agents.length === 0 ? {} : { agents: tombstones.agents }),
    ...(tombstones.groups.length === 0 ? {} : { groups: tombstones.groups }),
    ...(tombstones.edges.length === 0 ? {} : { edges: tombstones.edges }),
    ...(tombstones.proposals.length === 0 ? {} : { proposals: tombstones.proposals }),
  };
}

/**
 * Remembers ids the user deleted or decided, so a stale server copy merged after a manager's
 * turn cannot restore a deleted agent or group, a removed link or a decided proposal.
 */
export function addTombstones(
  state: AgentsWorkspaceState,
  add: WorkspaceTombstones,
): AgentsWorkspaceState {
  const current = state.tombstones ?? {};
  const next = cleanTombstones({
    agents: mergeIds(current.agents, add.agents),
    groups: mergeIds(current.groups, add.groups),
    edges: mergeIds(current.edges, add.edges),
    proposals: mergeIds(current.proposals, add.proposals),
  });
  if (next === undefined) return state;
  return { ...state, tombstones: next };
}

/**
 * The teams whose manager turn is running. Only their MCP tools (task plans, workflow apply)
 * write the server's copy during a turn, so a browser save must merge those teams first.
 */
export function managerTurnGroupIds(
  state: Pick<AgentsWorkspaceState, "groups" | "groupRequests">,
): ReadonlySet<string> {
  const running = new Set<string>();
  for (const request of state.groupRequests ?? []) {
    if (request.status !== "running" || request.interrupted !== undefined) continue;
    const group = state.groups.find((candidate) => candidate.id === request.groupId);
    if (
      group !== undefined &&
      (group.deputyId === request.agentId || group.leaderId === request.agentId)
    ) {
      running.add(request.groupId);
    }
  }
  return running;
}

export function managerTurnRunning(
  state: Pick<AgentsWorkspaceState, "groups" | "groupRequests">,
): boolean {
  return managerTurnGroupIds(state).size > 0;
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
 * The server's answer for a browser that has never held this project's workspace. A copy that is
 * still the untouched prototype sample counts as no copy: it came from a build that seeded every
 * new project, so a new install must open empty and overwrite it rather than show that team.
 */
export function resolveFirstServerRead(
  server: FirstServerRead,
  localCopy: boolean,
  isStarterTeam: (state: AgentsWorkspaceState) => boolean,
): FirstServerRead {
  if (server.status === "ok" && !localCopy && isStarterTeam(server.state)) {
    return { status: "empty" };
  }
  return server;
}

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
 * The server copy without the cards that were taken off the board here since it was saved. A card
 * that another tab started or tried again meanwhile stays: a member is on it.
 */
export function withoutRemovedTasks(
  remote: AgentsWorkspaceState,
  removed: ReadonlyMap<string, WorkspaceTask>,
): AgentsWorkspaceState {
  const tasks = remote.tasks.filter((task) => {
    const before = removed.get(task.id);
    if (before === undefined) return true;
    return isWaitingInQueue(before) ? !isWaitingInQueue(task) : task.startedAt !== before.startedAt;
  });
  return tasks.length === remote.tasks.length ? remote : { ...remote, tasks };
}

/**
 * Takes only the working teams from the server. Everything else and any tombstoned id stay as the
 * browser has them, so a stale copy cannot restore a deleted agent or team, revert another team's
 * link edit, or bring back a decided proposal.
 */
export function mergeTeamWorkspaceFromServer(
  local: AgentsWorkspaceState,
  remote: AgentsWorkspaceState,
  scopeGroupIds?: ReadonlySet<string>,
): AgentsWorkspaceState {
  const scoped = scopeGroupIds === undefined ? null : scopeGroupIds;
  const inScopeGroup = (groupId: string | null | undefined): boolean =>
    groupId != null && (scoped === null || scoped.has(groupId));

  const tombstones = {
    agents: new Set(mergeIds(local.tombstones?.agents, remote.tombstones?.agents)),
    groups: new Set(mergeIds(local.tombstones?.groups, remote.tombstones?.groups)),
    edges: new Set(mergeIds(local.tombstones?.edges, remote.tombstones?.edges)),
    proposals: new Set(mergeIds(local.tombstones?.proposals, remote.tombstones?.proposals)),
  };

  const localAgents = new Map(local.agents.map((agent) => [agent.id, agent]));
  const mergedAgents: WorkspaceAgent[] = [];
  const mergedAgentIds = new Set<string>();
  const addAgent = (agent: WorkspaceAgent) => {
    if (tombstones.agents.has(agent.id) || mergedAgentIds.has(agent.id)) return;
    if (agent.groupId !== null && tombstones.groups.has(agent.groupId)) return;
    mergedAgents.push(agent);
    mergedAgentIds.add(agent.id);
  };
  for (const remoteAgent of remote.agents) {
    if (scoped !== null && !inScopeGroup(remoteAgent.groupId)) continue;
    if (tombstones.agents.has(remoteAgent.id)) continue;
    const current = localAgents.get(remoteAgent.id);
    addAgent(
      current === undefined
        ? remoteAgent
        : {
            ...current,
            role: remoteAgent.role,
            instructions: remoteAgent.instructions,
            parentId: remoteAgent.parentId,
            x: remoteAgent.x,
            y: remoteAgent.y,
          },
    );
  }
  for (const agent of local.agents) addAgent(agent);

  const localGroups = new Map(local.groups.map((group) => [group.id, group]));
  const mergedGroups: WorkspaceGroup[] = [];
  const mergedGroupIds = new Set<string>();
  const addGroup = (group: WorkspaceGroup) => {
    if (tombstones.groups.has(group.id) || mergedGroupIds.has(group.id)) return;
    mergedGroups.push(group);
    mergedGroupIds.add(group.id);
  };
  for (const remoteGroup of remote.groups) {
    if (scoped !== null && !inScopeGroup(remoteGroup.id)) continue;
    if (tombstones.groups.has(remoteGroup.id)) continue;
    const current = localGroups.get(remoteGroup.id);
    addGroup(
      current === undefined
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
          },
    );
  }
  for (const group of local.groups) addGroup(group);

  // A manager replaces its team's links, so those come from the server. Other teams keep the
  // browser's links, which include edits made while the manager was working.
  const scopedAgentIds = new Set(
    mergedAgents.filter((agent) => inScopeGroup(agent.groupId)).map((agent) => agent.id),
  );
  const liveAgents = new Set(mergedAgents.map((agent) => agent.id));
  const inScopedGraph = (edge: { readonly source: string; readonly target: string }): boolean =>
    scoped !== null && (scopedAgentIds.has(edge.source) || scopedAgentIds.has(edge.target));
  const edges = [
    ...(scoped === null
      ? []
      : local.edges.filter(
          (edge) =>
            !inScopedGraph(edge) && liveAgents.has(edge.source) && liveAgents.has(edge.target),
        )),
    ...remote.edges.filter(
      (edge) =>
        (scoped === null || inScopedGraph(edge)) &&
        liveAgents.has(edge.source) &&
        liveAgents.has(edge.target) &&
        !tombstones.edges.has(edge.id) &&
        !tombstones.agents.has(edge.source) &&
        !tombstones.agents.has(edge.target),
    ),
  ];

  // A task the manager created appears; a task the browser is running keeps its live progress.
  const localTaskIds = new Set(local.tasks.map((task) => task.id));
  const tasks = [
    ...local.tasks.filter((task) => liveAgents.has(task.agentId)),
    ...remote.tasks.filter(
      (task) =>
        !localTaskIds.has(task.id) &&
        liveAgents.has(task.agentId) &&
        (scoped === null || scopedAgentIds.has(task.agentId)),
    ),
  ];

  // Proposals the user decided stay gone, and only a working team's manager adds new ones.
  const liveProposals = (proposal: WorkspaceProposal): boolean =>
    !tombstones.proposals.has(proposal.id) && liveAgents.has(proposal.createdBy);
  const proposals = (local.proposals ?? []).filter(liveProposals);
  const knownProposalIds = new Set(proposals.map((proposal) => proposal.id));
  for (const proposal of remote.proposals ?? []) {
    if (
      knownProposalIds.has(proposal.id) ||
      !liveProposals(proposal) ||
      (scoped !== null && !scopedAgentIds.has(proposal.createdBy))
    ) {
      continue;
    }
    proposals.push(proposal);
    knownProposalIds.add(proposal.id);
  }

  const localAt = Date.parse(local.updatedAt);
  const remoteAt = Date.parse(remote.updatedAt);
  const updatedAt =
    Number.isFinite(localAt) && Number.isFinite(remoteAt) && localAt > remoteAt
      ? local.updatedAt
      : remote.updatedAt;
  const nextTombstones = cleanTombstones({
    agents: [...tombstones.agents],
    groups: [...tombstones.groups],
    edges: [...tombstones.edges],
    proposals: [...tombstones.proposals],
  });

  return {
    ...local,
    agents: mergedAgents,
    edges,
    groups: mergedGroups,
    tasks,
    proposals,
    updatedAt,
    ...(nextTombstones === undefined ? {} : { tombstones: nextTombstones }),
  };
}

/**
 * Drops this browser's workflow edits (links, members' team, parent, position and prompt, removed
 * members) for the server's copy after a save was refused because a team runs. Everything else
 * stays local, so the next save carries no workflow change and goes through.
 */
export function rollbackWorkflowToServer(
  local: AgentsWorkspaceState,
  remote: AgentsWorkspaceState,
): AgentsWorkspaceState {
  const remoteAgents = new Map(remote.agents.map((agent) => [agent.id, agent]));
  const localIds = new Set(local.agents.map((agent) => agent.id));
  const agents: WorkspaceAgent[] = [
    ...local.agents.map((agent) => {
      const stored = remoteAgents.get(agent.id);
      return stored === undefined
        ? agent
        : {
            ...agent,
            groupId: stored.groupId,
            parentId: stored.parentId,
            x: stored.x,
            y: stored.y,
            instructions: stored.instructions,
          };
    }),
    ...remote.agents.filter((agent) => !localIds.has(agent.id)),
  ];
  const agentIds = new Set(agents.map((agent) => agent.id));
  const edges = remote.edges.filter(
    (edge) => agentIds.has(edge.source) && agentIds.has(edge.target),
  );
  const edgeIds = new Set(edges.map((edge) => edge.id));
  const current = local.tombstones ?? {};
  const tombstones = cleanTombstones({
    agents: uniqueIds(current.agents).filter((id) => !remoteAgents.has(id)),
    groups: uniqueIds(current.groups),
    edges: uniqueIds(current.edges).filter((id) => !edgeIds.has(id)),
    proposals: uniqueIds(current.proposals),
  });
  const { tombstones: _dropped, ...rest } = local;
  return {
    ...rest,
    agents,
    edges,
    ...(tombstones === undefined ? {} : { tombstones }),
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
