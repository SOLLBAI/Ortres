/**
 * Reply batching for team chats: people often send a thought as several short messages, so a
 * team waits a while after the last one and sends them to the agent as one request. Each new
 * message to the same agent restarts the wait.
 */

import type { AgentsWorkspaceState, WorkspaceGroup, WorkspaceMessage } from "./types";

/** How long a team waits after your last message when it has not chosen. */
export const DEFAULT_REPLY_DELAY_SECONDS = 0;

/** The waits offered in the team chat; 0 sends each message right away. */
export const REPLY_DELAY_CHOICES: ReadonlyArray<number> = [0, 15, 60, 120];

export function replyDelaySeconds(group: Pick<WorkspaceGroup, "replyDelaySeconds">): number {
  const seconds = group.replyDelaySeconds;
  return seconds === undefined || !Number.isFinite(seconds) || seconds < 0
    ? DEFAULT_REPLY_DELAY_SECONDS
    : seconds;
}

/** Adds a message to the team chat that waits, with the others to the same agent, to be sent. */
export function queueBatchedMessage(
  state: AgentsWorkspaceState,
  input: {
    readonly groupId: string;
    readonly agentId: string;
    readonly text: string;
    readonly id: string;
    readonly at: string;
  },
): AgentsWorkspaceState {
  const message: WorkspaceMessage = {
    id: input.id,
    role: "user",
    text: input.text,
    at: input.at,
    recipientId: input.agentId,
    visibility: "group",
    pending: true,
  };
  return {
    ...state,
    messages: {
      ...state.messages,
      [input.groupId]: [...(state.messages[input.groupId] ?? []), message],
    },
    updatedAt: input.at,
  };
}

/**
 * Takes back a message that is still waiting to be sent: nothing has reached an agent yet, so it
 * simply leaves the chat. A message that already went out stays.
 */
export function unsendWaitingMessage(
  state: AgentsWorkspaceState,
  input: { readonly groupId: string; readonly messageId: string },
): AgentsWorkspaceState {
  const log = state.messages[input.groupId] ?? [];
  if (!log.some((message) => message.id === input.messageId && message.pending === true)) {
    return state;
  }
  return {
    ...state,
    messages: {
      ...state.messages,
      [input.groupId]: log.filter((message) => message.id !== input.messageId),
    },
  };
}

export interface PendingBatch {
  readonly groupId: string;
  readonly agentId: string;
  /** In the order they were sent; the last one's id becomes the request's id. */
  readonly messageIds: ReadonlyArray<string>;
  readonly text: string;
  /** When the last message was sent: the wait runs from here. */
  readonly lastAt: string;
}

/** The messages still waiting to be sent, one batch per team and agent. */
export function pendingBatches(state: AgentsWorkspaceState): ReadonlyArray<PendingBatch> {
  const batches: PendingBatch[] = [];
  for (const group of state.groups) {
    const byAgent = new Map<string, WorkspaceMessage[]>();
    for (const message of state.messages[group.id] ?? []) {
      if (message.pending !== true || message.recipientId == null) continue;
      const list = byAgent.get(message.recipientId) ?? [];
      list.push(message);
      byAgent.set(message.recipientId, list);
    }
    for (const [agentId, messages] of byAgent) {
      batches.push({
        groupId: group.id,
        agentId,
        messageIds: messages.map((message) => message.id),
        text: messages.map((message) => message.text.trim()).join("\n\n"),
        lastAt: messages.at(-1)!.at,
      });
    }
  }
  return batches;
}

/** When a batch whose last message was sent at `lastAt` goes out. */
export function batchDeadline(lastAt: string, delaySeconds: number): number {
  return Date.parse(lastAt) + delaySeconds * 1000;
}

/** When the team's waiting messages go out, or null when none are waiting. */
export function groupBatchDeadline(
  state: AgentsWorkspaceState,
  group: Pick<WorkspaceGroup, "id" | "replyDelaySeconds">,
): number | null {
  const lastAt = pendingBatches(state)
    .filter((batch) => batch.groupId === group.id)
    .map((batch) => Date.parse(batch.lastAt))
    .reduce<number | null>((latest, at) => (latest === null || at > latest ? at : latest), null);
  return lastAt === null ? null : lastAt + replyDelaySeconds(group) * 1000;
}

/** The new wait for one waiting batch after its team's reply delay changed. */
export interface BatchWait {
  readonly groupId: string;
  readonly agentId: string;
  /** Sends now when not positive; otherwise how long from `now` the batch waits. */
  readonly delayMs: number;
}

/**
 * Re-times a team's waiting batches from each batch's own deadline after its reply delay
 * changed. Empty when nothing is waiting. A lower delay (including "right away") can make a
 * batch overdue, which reads as `delayMs <= 0`.
 */
export function rescheduleWaits(
  state: AgentsWorkspaceState,
  groupId: string,
  delaySeconds: number,
  now: number,
): ReadonlyArray<BatchWait> {
  return pendingBatches(state)
    .filter((batch) => batch.groupId === groupId)
    .map((batch) => ({
      groupId: batch.groupId,
      agentId: batch.agentId,
      delayMs: batchDeadline(batch.lastAt, delaySeconds) - now,
    }));
}
