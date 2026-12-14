import { msg } from "gt-react";

import type {
  AgentsWorkspaceState,
  AgentStatus,
  WorkspaceAgent,
  WorkspaceGroupRequest,
  WorkspaceTask,
} from "./types";

/** Member states that mean work is still underway, so the workflow must stay as it is. */
const WORKING_MEMBER_STATUSES: ReadonlyArray<AgentStatus> = [
  "running",
  "planning",
  "waiting",
  "blocked",
];

/** A task that has not finished yet. A paused team can still have one in flight. */
const ACTIVE_TASK_STATUSES: ReadonlyArray<WorkspaceTask["status"]> = ["queued", "running"];

type LockMember = Pick<WorkspaceAgent, "id" | "status"> & { readonly name?: string };

const nameList = (names: ReadonlyArray<string>): string => {
  const unique = [...new Set(names.map((name) => name.trim()).filter((name) => name.length > 0))];
  if (unique.length <= 1) return unique[0] ?? "";
  if (unique.length === 2) return `${unique[0]} and ${unique[1]}`;
  return `${unique.slice(0, -1).join(", ")} and ${unique[unique.length - 1]}`;
};

/** True while any member works, a live session runs, or a team task is queued or running. */
export function isTeamWorking(
  members: ReadonlyArray<Pick<WorkspaceAgent, "id" | "status">>,
  tasks: ReadonlyArray<Pick<WorkspaceTask, "agentId" | "status">>,
  groupRequests: ReadonlyArray<
    Pick<WorkspaceGroupRequest, "agentId" | "status" | "interrupted">
  > = [],
): boolean {
  if (members.some((member) => WORKING_MEMBER_STATUSES.includes(member.status))) return true;
  const memberIds = new Set(members.map((member) => member.id));
  if (
    groupRequests.some(
      (request) =>
        request.status === "running" &&
        request.interrupted === undefined &&
        memberIds.has(request.agentId),
    )
  ) {
    return true;
  }
  return tasks.some(
    (task) => memberIds.has(task.agentId) && ACTIVE_TASK_STATUSES.includes(task.status),
  );
}

/**
 * Why a team's workflow cannot be edited right now, or null when it can. The team may be
 * viewed at any time; only its workflow graph and apply actions wait for the work to finish.
 * The message names who is still working, so the editor says what to wait for.
 */
export function teamWorkflowLockReason(
  members: ReadonlyArray<LockMember>,
  tasks: ReadonlyArray<Pick<WorkspaceTask, "agentId" | "status">>,
  groupRequests: ReadonlyArray<
    Pick<WorkspaceGroupRequest, "agentId" | "status" | "interrupted">
  > = [],
): string | null {
  if (!isTeamWorking(members, tasks, groupRequests)) return null;
  const byId = new Map(members.map((member) => [member.id, member]));
  const working = new Set<string>();
  for (const member of members) {
    if (WORKING_MEMBER_STATUSES.includes(member.status)) working.add(member.id);
  }
  for (const request of groupRequests) {
    if (request.status === "running" && request.interrupted === undefined) {
      working.add(request.agentId);
    }
  }
  const memberIds = new Set(members.map((member) => member.id));
  for (const task of tasks) {
    if (memberIds.has(task.agentId) && ACTIVE_TASK_STATUSES.includes(task.status)) {
      working.add(task.agentId);
    }
  }
  const names = [...working].map((id) => byId.get(id)?.name ?? "").filter((name) => name !== "");
  const list = nameList(names);
  if (list === "") {
    return msg(
      "The team is running. The workflow can't be changed until it finishes. Try again after the run.",
    );
  }
  return names.length === 1
    ? msg(
        "The team is running ({names} is working). The workflow can't be changed until they finish. Try again after the run.",
        { names: list },
      )
    : msg(
        "The team is running ({names} are working). The workflow can't be changed until they finish. Try again after the run.",
        { names: list },
      );
}

/** The same decision for one team in a full workspace state. */
export function teamWorkflowLockReasonForGroup(
  state: Pick<AgentsWorkspaceState, "agents" | "tasks" | "groupRequests">,
  groupId: string,
): string | null {
  const members = state.agents.filter((agent) => agent.groupId === groupId);
  const memberIds = new Set(members.map((member) => member.id));
  return teamWorkflowLockReason(
    members,
    state.tasks.filter((task) => memberIds.has(task.agentId)),
    (state.groupRequests ?? []).filter((request) => memberIds.has(request.agentId)),
  );
}
