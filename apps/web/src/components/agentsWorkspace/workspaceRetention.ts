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

const settledTask = (task: AgentsWorkspaceState["tasks"][number]) =>
  task.status !== "queued" && task.status !== "running";

/** The finished tasks that waiting ones name by id. Without them those would wait forever. */
const awaitedIds = (tasks: AgentsWorkspaceState["tasks"]) =>
  new Set(tasks.flatMap((task) => (settledTask(task) ? [] : (task.queue?.afterIds ?? []))));

/** The latest `most` items. What `stays` names is never dropped, even when that leaves more. */
function keepLastUnless<T>(
  items: ReadonlyArray<T>,
  most: number,
  stays: (item: T) => boolean,
): ReadonlyArray<T> {
  let over = items.length - most;
  if (over <= 0) return items;
  const kept = items.filter((item) => {
    if (over === 0 || stays(item)) return true;
    over -= 1;
    return false;
  });
  return kept.length === items.length ? items : kept;
}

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
  // Open work stays however old it is: a dropped card was work nobody would ever do.
  const awaited = state.tasks.length > TASK_RETENTION ? awaitedIds(state.tasks) : null;
  const tasks = keepLastUnless(
    state.tasks,
    TASK_RETENTION,
    (task) => !settledTask(task) || awaited?.has(task.id) === true,
  );
  const requests = state.groupRequests ?? [];
  const groupRequests = keepLastUnless(
    requests,
    REQUEST_RETENTION,
    (request) => request.status === "running",
  );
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
 * The document a save uploads: the retained state, with the latest page of each conversation the
 * server merges into its history. A conversation whose list is still the one in `confirmed` (the
 * last save the server took) is left out, since the server keeps conversations a save omits.
 */
export function workspaceSaveJson(
  state: AgentsWorkspaceState,
  confirmed: AgentsWorkspaceState["messages"] | null = null,
): string {
  const retained = retainWorkspaceState(state);
  const messages: Record<
    string,
    ReadonlyArray<AgentsWorkspaceState["messages"][string][number]>
  > = {};
  for (const [conversationId, list] of Object.entries(retained.messages)) {
    if (confirmed !== null && confirmed[conversationId] === state.messages[conversationId]) {
      continue;
    }
    messages[conversationId] =
      list.length > SAVED_MESSAGE_PAGE ? list.slice(-SAVED_MESSAGE_PAGE) : list;
  }
  return JSON.stringify({ ...retained, messages });
}

/** What a settled task or request keeps of its long text when a save has to shrink. */
export const SHRUNK_TEXT_LENGTH = 1_000;

const shrink = (text: string) =>
  text.length > SHRUNK_TEXT_LENGTH ? `${text.slice(0, SHRUNK_TEXT_LENGTH)}…` : text;

/**
 * workspaceSaveJson under `maxLength`, or as close as it gets: settled work's long text is cut,
 * then the oldest settled tasks are left out. Unsettled work, members and chat stay whole, and
 * the browser's own copy is untouched. Over the limit, the server refused every save.
 */
export function fitWorkspaceSaveJson(
  state: AgentsWorkspaceState,
  confirmed: AgentsWorkspaceState["messages"] | null,
  maxLength: number,
): string {
  const whole = workspaceSaveJson(state, confirmed);
  if (whole.length <= maxLength) return whole;
  const shrunk: AgentsWorkspaceState = {
    ...state,
    tasks: state.tasks.map((task) =>
      settledTask(task)
        ? { ...task, title: shrink(task.title), result: shrink(task.result) }
        : task,
    ),
    groupRequests: (state.groupRequests ?? []).map((request) =>
      request.status === "running" ? request : { ...request, text: shrink(request.text) },
    ),
  };
  let json = workspaceSaveJson(shrunk, confirmed);
  let tasks = shrunk.tasks;
  const neededIds = awaitedIds(state.tasks);
  while (json.length > maxLength) {
    const settled = tasks.filter((task) => settledTask(task) && !neededIds.has(task.id));
    if (settled.length === 0) break;
    // Drop a tenth of what is left at a time, oldest first, so a large team needs few passes.
    const drop = new Set(settled.slice(0, Math.max(1, Math.ceil(settled.length / 10))));
    tasks = tasks.filter((task) => !drop.has(task));
    json = workspaceSaveJson({ ...shrunk, tasks }, confirmed);
  }
  return json;
}
