import type { AgentsWorkspaceState } from "./types";

/**
 * A team's in-memory history is retained, not unbounded: a long-lived team must stay responsive
 * and its saves must stay small. Recent work is what the UI shows and the tools act on.
 */
export const MESSAGE_RETENTION = 1_000;
export const TASK_RETENTION = 500;
export const REQUEST_RETENTION = 200;
export const EVENT_RETENTION = 200;
/** Only this many latest messages per conversation leave the browser; the server keeps older. */
export const SAVED_MESSAGE_PAGE = 200;

export function retainWorkspaceState(state: AgentsWorkspaceState): AgentsWorkspaceState {
  let changed = false;
  const messages: Record<
    string,
    ReadonlyArray<AgentsWorkspaceState["messages"][string][number]>
  > = {};
  for (const [conversationId, list] of Object.entries(state.messages)) {
    if (list.length > MESSAGE_RETENTION) {
      messages[conversationId] = list.slice(-MESSAGE_RETENTION);
      changed = true;
    } else {
      messages[conversationId] = list;
    }
  }
  const tasks =
    state.tasks.length > TASK_RETENTION ? state.tasks.slice(-TASK_RETENTION) : state.tasks;
  const requests = state.groupRequests ?? [];
  const groupRequests =
    requests.length > REQUEST_RETENTION ? requests.slice(-REQUEST_RETENTION) : requests;
  const events =
    state.events.length > EVENT_RETENTION ? state.events.slice(-EVENT_RETENTION) : state.events;
  if (tasks !== state.tasks || groupRequests !== requests || events !== state.events) {
    changed = true;
  }
  return changed
    ? {
        ...state,
        messages,
        tasks,
        groupRequests,
        events,
      }
    : state;
}

/**
 * The document a save uploads: the retained state, with only the latest page of each conversation.
 * The server merges it into the history it already holds, so older messages are not lost.
 */
export function workspaceSaveJson(state: AgentsWorkspaceState): string {
  const retained = retainWorkspaceState(state);
  const messages: Record<
    string,
    ReadonlyArray<AgentsWorkspaceState["messages"][string][number]>
  > = {};
  for (const [conversationId, list] of Object.entries(retained.messages)) {
    messages[conversationId] =
      list.length > SAVED_MESSAGE_PAGE ? list.slice(-SAVED_MESSAGE_PAGE) : list;
  }
  // @effect-diagnostics-next-line globalJsonInEffect:off - this is the opaque workspace document.
  return JSON.stringify({ ...retained, messages });
}
