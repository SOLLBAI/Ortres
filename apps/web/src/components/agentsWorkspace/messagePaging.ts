import type { AgentsWorkspaceState, WorkspaceMessage } from "./types";

/**
 * How many messages the Agents workspace opens with per conversation, and how many older messages
 * each request at the top of a chat adds. The server keeps the full history; only these windows
 * travel to the browser.
 */
export const INITIAL_MESSAGE_PAGE = 60;
export const OLDER_MESSAGE_PAGE = 40;

/**
 * Drops the older messages of conversations nobody is looking at, back to the opening page, once a
 * server save holds them. Conversations in `keep` (open, or with running work) are left whole.
 * Returns the same state when nothing was dropped, with the conversations that now have older
 * messages on the server.
 */
export function trimToHotWindow(
  state: AgentsWorkspaceState,
  saved: AgentsWorkspaceState,
  keep: ReadonlySet<string>,
): { readonly state: AgentsWorkspaceState; readonly trimmed: ReadonlyArray<string> } {
  const trimmed: string[] = [];
  let messages: Record<string, ReadonlyArray<WorkspaceMessage>> | null = null;
  for (const [conversationId, list] of Object.entries(state.messages)) {
    if (keep.has(conversationId) || list.length <= INITIAL_MESSAGE_PAGE) continue;
    const savedIds = new Set((saved.messages[conversationId] ?? []).map((message) => message.id));
    const limit = list.length - INITIAL_MESSAGE_PAGE;
    let drop = 0;
    while (drop < limit && savedIds.has(list[drop]!.id)) drop += 1;
    if (drop === 0) continue;
    messages ??= { ...state.messages };
    messages[conversationId] = list.slice(drop);
    trimmed.push(conversationId);
  }
  return messages === null ? { state, trimmed } : { state: { ...state, messages }, trimmed };
}

/** Conversations whose messages a running request or a working member may still read. */
export function busyConversationIds(state: AgentsWorkspaceState): ReadonlySet<string> {
  const busy = new Set<string>();
  for (const request of state.groupRequests ?? []) {
    if (request.status !== "running") continue;
    busy.add(request.groupId);
    busy.add(request.agentId);
  }
  for (const agent of state.agents) {
    if (!["running", "planning", "waiting", "blocked"].includes(agent.status)) continue;
    busy.add(agent.id);
    if (agent.groupId !== null) busy.add(agent.groupId);
  }
  return busy;
}
