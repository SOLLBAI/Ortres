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

/** Applies the team rule to a whole workspace write, returning the same state when it holds. */
export function enforceTeamManagers(state: AgentsWorkspaceState): AgentsWorkspaceState {
  const groups = normalizeTeamManagers(state.groups, state.agents);
  return groups === state.groups ? state : { ...state, groups };
}
