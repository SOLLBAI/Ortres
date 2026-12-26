import { memberHasWorkOut, memberHeldAfterFailure } from "@ortres/shared/teamWork";

import { taskHeadline } from "./groupChat";
import { managerSettings } from "./managerPackage";
import { pendingBatches } from "./replyBatching";
import {
  latestTaskOf,
  mayTake,
  queuedTasks,
  runningWorkOwner,
  stoppedByUser,
  unblocked,
  waitsForHand,
} from "./taskQueue";
import { isGroupDeleted } from "./teamDeletion";
import type { AgentsWorkspaceState, WorkspaceGroup, WorkspaceGroupRequest } from "./types";

const IDLE_WAKE = "idle-wake-";
const MAX_CARDS_NAMED = 10;

/** When the user last wrote in the team chat; "" when never. */
function userWroteAt(state: AgentsWorkspaceState, groupId: string): string {
  const message = (state.messages[groupId] ?? []).findLast(
    (candidate) =>
      candidate.role === "user" && candidate.senderId == null && candidate.visibility !== "session",
  );
  return message?.at ?? "";
}

/** Whether the user stopped this agent's latest work and has not written in the chat since. */
function userStopStands(
  state: AgentsWorkspaceState,
  agentId: string,
  requests: ReadonlyArray<WorkspaceGroupRequest>,
  wroteAt: string,
): boolean {
  const request = requests.findLast((candidate) => candidate.agentId === agentId);
  if (request?.stopRequested !== true || request.cancelledBy !== undefined) return false;
  const task = latestTaskOf(state.tasks, agentId);
  return task?.status === "stopped" && wroteAt < (task.finishedAt ?? request.createdAt);
}

/**
 * Whether nobody in the team works, starts or waits for the user: no run going or held for
 * Continue, no message or proposal of the user's to come, and no stop of the user's that stands.
 */
export function teamStandsIdle(
  state: AgentsWorkspaceState,
  group: WorkspaceGroup,
  /** Members whose request is being claimed: not in the state yet. */
  starting: ReadonlySet<string>,
): boolean {
  const team = state.agents.filter((agent) => agent.groupId === group.id);
  const manager = team.find((agent) => agent.id === group.deputyId);
  if (manager === undefined || manager.pausedByUser === true || isGroupDeleted(group)) return false;
  const requests = (state.groupRequests ?? []).filter((request) => request.groupId === group.id);
  if (requests.some((request) => request.status === "running")) return false;
  if (team.some((agent) => starting.has(agent.id))) return false;
  if (pendingBatches(state).some((batch) => batch.groupId === group.id)) return false;
  if ((state.proposals ?? []).some((proposal) => team.some(({ id }) => id === proposal.createdBy)))
    return false;
  const last = requests.findLast((request) => request.agentId === manager.id);
  // A failed run would fail again, and past the hand-off limit the chain waits for the user.
  if (last?.status === "failed") return false;
  if ((last?.depth ?? 0) + 1 > managerSettings(group).handoffLimit) return false;
  const wroteAt = userWroteAt(state, group.id);
  return !team.some((agent) => userStopStands(state, agent.id, requests, wroteAt));
}

/** One id per team and set of open cards, so the server's lease lets each set wake once. */
function idleWakeId(groupId: string, taskIds: ReadonlyArray<string>): string {
  let forward = 0x811c9dc5;
  let backward = 0x9dc5811c;
  const text = [groupId, ...taskIds.toSorted()].join("\n");
  for (let index = 0; index < text.length; index += 1) {
    forward = Math.imul(forward ^ text.charCodeAt(index), 0x01000193) >>> 0;
    backward = Math.imul(backward ^ text.charCodeAt(text.length - 1 - index), 0x01000193) >>> 0;
  }
  return `${IDLE_WAKE}${forward.toString(36)}${backward.toString(36)}`;
}

/**
 * The turn that has a manager hand out the cards it left in To do while its whole team stands
 * idle (see teamStandsIdle), or null. Two rules keep it from going round, both read from the
 * saved requests so they hold after a reload and in another tab: one wake per set of open cards,
 * and none after a wake until the user wrote or a member finished work.
 */
export function idleManagerTurn(
  state: AgentsWorkspaceState,
  group: WorkspaceGroup,
  /** The user just let the team go on, which counts as the user writing. */
  letGo = false,
): {
  readonly requestId: string;
  readonly groupId: string;
  readonly agentId: string;
  readonly text: string;
  readonly depth: number;
} | null {
  const managerId = group.deputyId;
  if (managerId == null) return null;
  const members = state.agents.filter(
    (agent) => agent.groupId === group.id && agent.id !== managerId,
  );
  const open = queuedTasks(state.tasks, group.id).filter(
    (task) =>
      waitsForHand(task) &&
      unblocked(task, state.tasks) &&
      runningWorkOwner(state.tasks, members, task.title) === undefined,
  );
  const free = members.filter(
    (member) =>
      member.pausedByUser !== true &&
      !memberHasWorkOut(state, member.id) &&
      !memberHeldAfterFailure(state, member) &&
      !stoppedByUser(state, member.id),
  );
  const ready = open.filter((task) => free.some((member) => mayTake(task, member.id)));
  if (ready.length === 0) return null;

  const requestId = idleWakeId(
    group.id,
    open.map((task) => task.id),
  );
  const requests = (state.groupRequests ?? []).filter((request) => request.groupId === group.id);
  if (requests.some((request) => request.id === requestId)) return null;
  const lastWake = requests.findLast((request) => request.id.startsWith(IDLE_WAKE));
  if (
    lastWake !== undefined &&
    !letGo &&
    userWroteAt(state, group.id) <= lastWake.createdAt &&
    !requests.some(
      (request) =>
        request.agentId !== managerId &&
        request.handoffTaskId !== undefined &&
        request.status === "done" &&
        request.createdAt >= lastWake.createdAt,
    )
  ) {
    return null;
  }

  const names = (ids: ReadonlyArray<string>) =>
    members.flatMap((member) => (ids.includes(member.id) ? [`@${member.name}`] : [])).join(", ");
  const cards = ready.slice(0, MAX_CARDS_NAMED).map((task) => {
    const pool = names(task.queue?.pool ?? []);
    return `${task.card === undefined ? "" : `#${task.card} `}${taskHeadline(task.title)}${pool === "" ? "" : ` (for ${pool})`}`;
  });
  const more = ready.length - cards.length;
  return {
    requestId,
    groupId: group.id,
    agentId: managerId,
    text: [
      "[Nobody in the team is working, and these cards wait in To do]",
      ...cards,
      ...(more > 0 ? [`and ${more} more`] : []),
      `Free now: ${free.map((member) => `@${member.name}`).join(", ")}.`,
      "Hand out the next cards now, one per free member, in one team_send with `tasks: [{ card: N, to: name }]`.",
      "If you wait for the user or for someone else, hand out only what does not depend on that, or just say in one short message what you wait for. Do not go on without an answer you asked the user for, and hand out nothing if the user told you to stop or wait.",
    ].join("\n"),
    depth: 0,
  };
}
