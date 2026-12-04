import { decodeOptions, msg } from "gt-react";

import { m } from "~/i18n/messages";

import { startAgents } from "./orchestration";
import { isGroupDeleted } from "./teamDeletion";
import type { AgentsWorkspaceState, WorkspaceGroupRequest, WorkspaceMessage } from "./types";

/**
 * Delivers a group request to exactly one member and starts its working session. The user's
 * message is the only thing added to the group channel here; the agent's work (events, task
 * progress) stays out of it until the single final answer is posted.
 */
export function startGroupRequest(
  state: AgentsWorkspaceState,
  input: {
    readonly groupId: string;
    readonly agentId: string;
    readonly text: string;
    readonly requestId: string;
    readonly at: string;
  },
): AgentsWorkspaceState {
  const group = state.groups.find((candidate) => candidate.id === input.groupId);
  const agent = state.agents.find(
    (candidate) => candidate.id === input.agentId && candidate.groupId === input.groupId,
  );
  if (group === undefined || isGroupDeleted(group) || agent === undefined) return state;

  // startAgents titles the task from currentTask, so claim the request before starting.
  const claimed: AgentsWorkspaceState = {
    ...state,
    agents: state.agents.map((candidate) =>
      candidate.id === agent.id
        ? {
            ...candidate,
            status: "idle" as const,
            progress: 0,
            currentTask: input.text,
          }
        : candidate,
    ),
  };
  const started = startAgents(claimed, [agent.id]);
  const message: WorkspaceMessage = {
    id: input.requestId,
    role: "user",
    text: input.text,
    at: input.at,
    recipientId: agent.id,
    requestId: input.requestId,
    visibility: "group",
  };
  const request: WorkspaceGroupRequest = {
    id: input.requestId,
    groupId: input.groupId,
    agentId: agent.id,
    messageId: input.requestId,
    text: input.text,
    status: "running",
    createdAt: input.at,
  };
  return {
    ...started,
    messages: {
      ...started.messages,
      [input.groupId]: [...(started.messages[input.groupId] ?? []), message],
    },
    groupRequests: [...(started.groupRequests ?? []), request],
    updatedAt: input.at,
  };
}

const FINAL_AGENT_STATUSES = new Set(["completed", "failed", "blocked"]);

/**
 * Posts the one final answer for each finished request. Idempotent per request: a second run (or a
 * reload followed by a late tick) finds the existing final message and only settles the ledger.
 */
export function finalizeGroupRequests(
  state: AgentsWorkspaceState,
  input: { readonly at: string; readonly newId: () => string },
): AgentsWorkspaceState {
  const requests = state.groupRequests ?? [];
  if (requests.length === 0) return state;
  const messages: Record<string, ReadonlyArray<WorkspaceMessage>> = { ...state.messages };
  let changed = false;
  const nextRequests = requests.map((request) => {
    if (request.status !== "running") return request;
    const agent = state.agents.find((candidate) => candidate.id === request.agentId);
    if (agent === undefined || !FINAL_AGENT_STATUSES.has(agent.status)) return request;
    const succeeded = agent.status === "completed";
    const log = messages[request.groupId] ?? [];
    if (!log.some((message) => message.requestId === request.messageId && message.final === true)) {
      const final: WorkspaceMessage = {
        id: input.newId(),
        role: "agent",
        text: succeeded
          ? msg("Done: {task}", { task: request.text })
          : msg("Could not finish: {task}", { task: request.text }),
        at: input.at,
        senderId: request.agentId,
        recipientId: null,
        requestId: request.messageId,
        replyToId: request.messageId,
        visibility: "group",
        final: true,
      };
      messages[request.groupId] = [...log, final];
    }
    changed = true;
    return { ...request, status: succeeded ? ("done" as const) : ("failed" as const) };
  });
  if (!changed) return state;
  return { ...state, messages, groupRequests: nextRequests, updatedAt: input.at };
}

/**
 * What the group channel shows: the request itself and its one final answer. Messages from before
 * this contract (no request id) stay visible, so existing saved chats keep working.
 */
export function isGroupVisibleMessage(message: WorkspaceMessage): boolean {
  if (message.visibility === "session") return false;
  if (message.requestId === undefined) return true;
  return message.role === "user" || message.final === true;
}

/**
 * The text to show for a workspace message. Replies the app writes itself are stored as `msg()`
 * strings (so they follow the UI language); those are resolved here. Anything else, such as what
 * the user typed, is shown as is so braces in it are never read as placeholders.
 */
export function workspaceMessageText(text: string): string {
  return typeof decodeOptions(text)?.$_source === "string" ? m(text) : text;
}
