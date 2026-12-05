import { msg } from "gt-react";

import type { AgentsWorkspaceState, AgentStatus, WorkspaceAgent, WorkspaceTask } from "./types";

/** Member states that mean work is still underway, so the workflow must stay as it is. */
const WORKING_MEMBER_STATUSES: ReadonlyArray<AgentStatus> = [
  "running",
  "planning",
  "waiting",
  "blocked",
];

/** A task that has not finished yet. A paused team can still have one in flight. */
const ACTIVE_TASK_STATUSES: ReadonlyArray<WorkspaceTask["status"]> = ["queued", "running"];

/** True while any member works or any of the team's tasks is queued or running. */
export function isTeamWorking(
  members: ReadonlyArray<Pick<WorkspaceAgent, "id" | "status">>,
  tasks: ReadonlyArray<Pick<WorkspaceTask, "agentId" | "status">>,
): boolean {
  if (members.some((member) => WORKING_MEMBER_STATUSES.includes(member.status))) return true;
  const memberIds = new Set(members.map((member) => member.id));
  return tasks.some(
    (task) => memberIds.has(task.agentId) && ACTIVE_TASK_STATUSES.includes(task.status),
  );
}

/**
 * Why a team's workflow cannot be edited right now, or null when it can. The team may be
 * viewed at any time; only its workflow graph and apply actions wait for the work to finish.
 */
export function teamWorkflowLockReason(
  members: ReadonlyArray<Pick<WorkspaceAgent, "id" | "status">>,
  tasks: ReadonlyArray<Pick<WorkspaceTask, "agentId" | "status">>,
): string | null {
  return isTeamWorking(members, tasks)
    ? msg("The team is working. You can edit the workflow when all work finishes.")
    : null;
}

/** The same decision for one team in a full workspace state. */
export function teamWorkflowLockReasonForGroup(
  state: Pick<AgentsWorkspaceState, "agents" | "tasks">,
  groupId: string,
): string | null {
  const members = state.agents.filter((agent) => agent.groupId === groupId);
  const memberIds = new Set(members.map((member) => member.id));
  return teamWorkflowLockReason(
    members,
    state.tasks.filter((task) => memberIds.has(task.agentId)),
  );
}
