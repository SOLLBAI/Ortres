import type { AgentsWorkspaceState, WorkspaceAgent, WorkspaceGroup } from "./types";

/**
 * A team has exactly one manager: `leaderId` and `deputyId` name the same live member.
 *
 * Removing the manager, adding a member, or editing the ids can never leave two managers or
 * none: a surviving manager keeps the role, then the old leader, then the first member. A team
 * with no members left stays as an empty team (its add-member flow still opens), with no ids.
 */
export function normalizeTeamManagers(
  groups: ReadonlyArray<WorkspaceGroup>,
  agents: ReadonlyArray<Pick<WorkspaceAgent, "id" | "groupId">>,
): ReadonlyArray<WorkspaceGroup> {
  let changed = false;
  const next: WorkspaceGroup[] = [];
  for (const group of groups) {
    const members = agents.filter((agent) => agent.groupId === group.id);
    if (members.length === 0) {
      if (group.leaderId === null && group.deputyId === null) {
        next.push(group);
        continue;
      }
      changed = true;
      next.push({ ...group, leaderId: null, deputyId: null });
      continue;
    }
    const managerId =
      members.find((member) => member.id === group.deputyId)?.id ??
      members.find((member) => member.id === group.leaderId)?.id ??
      members[0]!.id;
    if (group.leaderId === managerId && group.deputyId === managerId) {
      next.push(group);
      continue;
    }
    changed = true;
    next.push({ ...group, leaderId: managerId, deputyId: managerId });
  }
  return changed ? next : groups;
}

/**
 * Moves a new manager into the old manager's place in the team's workflow, and the old manager
 * into the new one's: their canvas positions, their parents, every member that reported to either,
 * and every link touching either trade places. Without it, making a member manager left the
 * workflow drawn around the old manager, so the old manager still handed out the work.
 */
export function swapManagerPlaces(
  state: AgentsWorkspaceState,
  groupId: string,
  oldManagerId: string,
  newManagerId: string,
): AgentsWorkspaceState {
  if (oldManagerId === newManagerId) return state;
  const oldManager = state.agents.find(
    (agent) => agent.id === oldManagerId && agent.groupId === groupId,
  );
  const newManager = state.agents.find(
    (agent) => agent.id === newManagerId && agent.groupId === groupId,
  );
  if (oldManager === undefined || newManager === undefined) return state;
  const swap = (id: string | null): string | null =>
    id === oldManagerId ? newManagerId : id === newManagerId ? oldManagerId : id;
  const agents = state.agents.map((agent) => {
    if (agent.id === newManagerId) {
      return { ...agent, x: oldManager.x, y: oldManager.y, parentId: swap(oldManager.parentId) };
    }
    if (agent.id === oldManagerId) {
      return { ...agent, x: newManager.x, y: newManager.y, parentId: swap(newManager.parentId) };
    }
    if (agent.groupId !== groupId) return agent;
    const parentId = swap(agent.parentId);
    return parentId === agent.parentId ? agent : { ...agent, parentId };
  });
  const edges = state.edges.map((edge) => {
    const source = swap(edge.source)!;
    const target = swap(edge.target)!;
    return source === edge.source && target === edge.target ? edge : { ...edge, source, target };
  });
  return { ...state, agents, edges };
}

/** The team's single manager, as `normalizeTeamManagers` keeps it. */
export function teamManagerId(
  group: Pick<WorkspaceGroup, "leaderId" | "deputyId"> | undefined,
): string | null {
  return group?.deputyId ?? group?.leaderId ?? null;
}

/** Applies the team rule to a whole workspace write, returning the same state when it holds. */
export function enforceTeamManagers(state: AgentsWorkspaceState): AgentsWorkspaceState {
  const groups = normalizeTeamManagers(state.groups, state.agents);
  return groups === state.groups ? state : { ...state, groups };
}
