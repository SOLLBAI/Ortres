/* oxlint-disable t3code/no-untranslated-copy -- team events are user data, not static UI chrome. */
import type { AgentsWorkspaceState, WorkspaceAgent, WorkspaceGroup, WorkspaceTask } from "./types";
import { enforceTeamManagers } from "./teamManager";
import { newId } from "./workspaceData";

/** Statuses that mean a member is still working, so the team cannot change shape. */
const TEAM_WORKING_STATUSES: ReadonlyArray<WorkspaceAgent["status"]> = [
  "running",
  "planning",
  "waiting",
  "blocked",
];

export type RemoveAgentFromTeamBlock =
  | "missing-agent"
  | "not-in-team"
  | "is-manager"
  | "team-has-tasks"
  | "team-active";

/**
 * Why an agent cannot leave its team right now, or null when it can. Mirrors the mutation below:
 * a team with unfinished tasks or a working member is busy, and its leader/deputy holds a reference that
 * has to move to another member first.
 */
export function agentRemovalBlock(input: {
  readonly group: Pick<WorkspaceGroup, "id" | "leaderId" | "deputyId">;
  readonly members: ReadonlyArray<Pick<WorkspaceAgent, "id" | "status">>;
  readonly tasks: ReadonlyArray<Pick<WorkspaceTask, "agentId" | "status">>;
  readonly agentId: string;
}): RemoveAgentFromTeamBlock | null {
  if (!input.members.some((member) => member.id === input.agentId)) return "not-in-team";
  if (input.group.leaderId === input.agentId || input.group.deputyId === input.agentId) {
    return "is-manager";
  }
  // Only work still to do holds the team; finished and failed tasks are history.
  const memberIds = new Set(input.members.map((member) => member.id));
  if (
    input.tasks.some(
      (task) =>
        memberIds.has(task.agentId) && (task.status === "queued" || task.status === "running"),
    )
  ) {
    return "team-has-tasks";
  }
  if (input.members.some((member) => TEAM_WORKING_STATUSES.includes(member.status))) {
    return "team-active";
  }
  return null;
}

export interface RemoveAgentFromTeamResult {
  readonly state: AgentsWorkspaceState;
  readonly blocked: RemoveAgentFromTeamBlock | null;
}

/**
 * Kicks one agent out of its team. The agent itself is kept as a standalone agent; its links are
 * removed (downstream members may be orphaned), and tasks and messages are left untouched because
 * the team must be idle to get here.
 */
export function removeAgentFromTeamInState(
  state: AgentsWorkspaceState,
  agentId: string,
): RemoveAgentFromTeamResult {
  const agent = state.agents.find((candidate) => candidate.id === agentId);
  if (agent === undefined) return { state, blocked: "missing-agent" };
  const group = state.groups.find((candidate) => candidate.id === agent.groupId);
  if (agent.groupId === null || group === undefined) {
    return { state, blocked: "not-in-team" };
  }
  const members = state.agents.filter((candidate) => candidate.groupId === group.id);
  const blocked = agentRemovalBlock({ group, members, tasks: state.tasks, agentId });
  if (blocked !== null) return { state, blocked };
  const updatedAt = new Date().toISOString();
  return {
    state: enforceTeamManagers({
      ...state,
      agents: state.agents.map((candidate) =>
        candidate.id === agentId
          ? { ...candidate, groupId: null, parentId: null, updatedAt }
          : candidate,
      ),
      edges: state.edges.filter((edge) => edge.source !== agentId && edge.target !== agentId),
      updatedAt,
    }),
    blocked: null,
  };
}

export function addTeamToState(
  current: AgentsWorkspaceState,
  group: WorkspaceGroup,
  agents: ReadonlyArray<WorkspaceAgent>,
  leaderId: string,
): AgentsWorkspaceState {
  // A double submit or a retried save must not append the same team twice.
  if (current.groups.some((existing) => existing.id === group.id)) return current;
  const at = new Date().toISOString();
  const next = enforceTeamManagers({
    ...current,
    groups: [...current.groups, group],
    agents: [
      ...current.agents,
      ...agents.map((agent) => ({
        ...agent,
        groupId: group.id,
        executionModeSource: "team" as const,
      })),
    ],
    edges: [
      ...current.edges,
      ...agents
        .filter((agent) => agent.id !== leaderId)
        .map((agent) => ({
          id: newId(),
          source: leaderId,
          target: agent.id,
          kind: "delegation" as const,
          condition: "always" as const,
        })),
    ],
    updatedAt: at,
  });
  const managerId = next.groups.find((candidate) => candidate.id === group.id)?.leaderId;
  const manager = agents.find((agent) => agent.id === managerId);
  return {
    ...next,
    events: [
      ...next.events,
      {
        id: newId(),
        at,
        agentId: null,
        groupId: group.id,
        tone: "success" as const,
        text: `Team "${group.name}" created with ${agents.length} member${agents.length === 1 ? "" : "s"}; manager: ${manager?.name ?? "none"}.`,
      },
    ],
  };
}
