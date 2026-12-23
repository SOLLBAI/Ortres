import { msg } from "gt-react";

import type { SessionTurnView } from "./groupChat";
import { teamToolPattern } from "./teamToolName";
import type { AgentsWorkspaceState, WorkspaceGroupRequest, WorkspaceMessage } from "./types";

/** A manager's team_cancel call: members whose runs it ends, and why. */
export interface TeamCancel {
  readonly members: ReadonlyArray<string>;
  readonly reason: string;
  /** The chat already says why, as for a card taken back. */
  readonly quiet?: true;
}

export const CANCEL_TOOL = teamToolPattern("team_cancel");

/** The team_cancel calls the server accepted in the run, in order. */
export function runCancels(view: SessionTurnView, runId: string): ReadonlyArray<TeamCancel> {
  return (view.turnItems ?? []).flatMap((item): ReadonlyArray<TeamCancel> => {
    if (item.runId !== runId || item.type !== "dynamic_tool" || item.status === "failed") return [];
    if (!CANCEL_TOOL.test(item.toolName ?? "")) return [];
    const input = (item.input ?? {}) as { readonly members?: unknown; readonly reason?: unknown };
    const members = Array.isArray(input.members)
      ? input.members.filter(
          (name): name is string => typeof name === "string" && name.trim() !== "",
        )
      : [];
    const reason = typeof input.reason === "string" ? input.reason.trim() : "";
    return members.length === 0 ? [] : [{ members, reason }];
  });
}

const plainName = (name: string) => name.trim().replace(/^@/, "").trim().toLowerCase();

/**
 * Marks the runs a manager cancelled when its turn ended: each is stopped like the user's Stop,
 * but settles without waiting for Continue and without telling the manager, which asked for it.
 * `stop` are runs to interrupt in their sessions; `held` already stopped and only need settling.
 */
export function applyTeamCancels(
  state: AgentsWorkspaceState,
  input: {
    readonly groupId: string;
    readonly managerId: string;
    readonly cancels: ReadonlyArray<TeamCancel>;
    readonly at: string;
    readonly newId: () => string;
  },
): {
  readonly state: AgentsWorkspaceState;
  readonly stop: ReadonlyArray<WorkspaceGroupRequest>;
  readonly held: ReadonlyArray<WorkspaceGroupRequest>;
} {
  const group = state.groups.find((candidate) => candidate.id === input.groupId);
  const manager = state.agents.find((agent) => agent.id === input.managerId);
  if (group === undefined || manager === undefined || group.deputyId !== input.managerId) {
    return { state, stop: [], held: [] };
  }
  const reasons = new Map<string, string>();
  const quiet = new Set<string>();
  for (const cancel of input.cancels) {
    for (const name of cancel.members) {
      const agent = state.agents.find(
        (candidate) =>
          candidate.groupId === input.groupId &&
          candidate.id !== input.managerId &&
          plainName(candidate.name) === plainName(name),
      );
      if (agent === undefined || reasons.has(agent.id)) continue;
      reasons.set(agent.id, cancel.reason);
      if (cancel.quiet === true) quiet.add(agent.id);
    }
  }
  const targets = (state.groupRequests ?? []).filter(
    (request) =>
      request.groupId === input.groupId &&
      request.status === "running" &&
      request.stopRequested !== true &&
      reasons.has(request.agentId),
  );
  if (targets.length === 0) return { state, stop: [], held: [] };
  const marked = new Map(
    targets.map((request) => [
      request.id,
      {
        ...request,
        stopRequested: true,
        cancelledBy: { agentId: input.managerId, reason: reasons.get(request.agentId) ?? "" },
      } satisfies WorkspaceGroupRequest,
    ]),
  );
  const told = new Set(
    targets.flatMap((request) => (quiet.has(request.agentId) ? [] : [request.agentId])),
  );
  const notes = [...told].map((agentId): WorkspaceMessage => {
    const reason = reasons.get(agentId) ?? "";
    const name = state.agents.find((agent) => agent.id === agentId)?.name ?? "";
    return {
      id: input.newId(),
      role: "system",
      text:
        reason === ""
          ? msg("@{manager} cancelled @{name}'s run.", { manager: manager.name, name })
          : msg("@{manager} cancelled @{name}'s run: {reason}", {
              manager: manager.name,
              name,
              reason,
            }),
      at: input.at,
      visibility: "group",
    };
  });
  const requests = [...marked.values()];
  const cancelledTasks = new Set(requests.flatMap((request) => request.handoffTaskId ?? []));
  return {
    state: {
      ...state,
      tasks: state.tasks.map((task) =>
        cancelledTasks.has(task.id) ? { ...task, cancelled: true } : task,
      ),
      groupRequests: (state.groupRequests ?? []).map(
        (request) => marked.get(request.id) ?? request,
      ),
      messages: {
        ...state.messages,
        [input.groupId]: [...(state.messages[input.groupId] ?? []), ...notes],
      },
    },
    stop: requests.filter((request) => request.interrupted === undefined),
    held: requests.filter((request) => request.interrupted !== undefined),
  };
}
