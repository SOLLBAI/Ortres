import type { Task, TaskPhase, TaskPriority, TaskStatus } from "@ortres/contracts";

const BOARD_PLACE = {
  todo: "open",
  in_progress: "open",
  in_review: "open",
  blocked: "open",
  done: "closed",
  cancelled: "closed",
  failed: "closed",
} as const satisfies Record<TaskStatus, "open" | "closed">;

export const OPEN_TASK_STATUSES: ReadonlyArray<TaskStatus> = [
  "todo",
  "in_progress",
  "in_review",
  "blocked",
];

export function isClosedTaskStatus(status: TaskStatus): boolean {
  return BOARD_PLACE[status] === "closed";
}

// Mirrors MANUAL_STATUSES in apps/server/src/tasks/TaskService.ts: the server
// rejects every other target status when a user sets it. Only `failed` stays
// with the agent; the server still guards `done` for parts and confirmation.
export const USER_SETTABLE_TASK_STATUSES: ReadonlyArray<TaskStatus> = [
  "todo",
  "in_progress",
  "in_review",
  "blocked",
  "done",
  "cancelled",
];

// TaskService.persistStatus checks only the target status, so a user may move
// any closed task, `done` included, back to To do.
export function canReopenTask(status: TaskStatus): boolean {
  return isClosedTaskStatus(status) && USER_SETTABLE_TASK_STATUSES.includes("todo");
}

export function taskBoardCounts(
  tasks: ReadonlyArray<Task>,
  columnStatuses: ReadonlyArray<TaskStatus>,
): { readonly shown: number; readonly closed: number } {
  const closed = tasks.filter((task) => isClosedTaskStatus(task.status)).length;
  const inColumns = tasks.filter((task) => columnStatuses.includes(task.status)).length;
  return { shown: inColumns + closed, closed };
}

export interface TaskEditValues {
  readonly title: string;
  readonly description: string;
  readonly priority: TaskPriority;
  readonly phase: TaskPhase;
  readonly assignedAgent: string | null;
}

// The dialog keeps its opening values, so a save may write over a change another
// actor made meanwhile. Send only what the user edited, measured against opening.
export function taskDetailPatch(
  initial: TaskEditValues,
  edited: TaskEditValues,
): Partial<TaskEditValues> {
  const patch: { -readonly [K in keyof TaskEditValues]?: TaskEditValues[K] } = {};
  if (edited.title !== initial.title) patch.title = edited.title;
  if (edited.description !== initial.description) patch.description = edited.description;
  if (edited.priority !== initial.priority) patch.priority = edited.priority;
  if (edited.phase !== initial.phase) patch.phase = edited.phase;
  if (edited.assignedAgent !== initial.assignedAgent) patch.assignedAgent = edited.assignedAgent;
  return patch;
}

export function taskStatusChange(
  current: TaskStatus,
  picked: TaskStatus,
  blockedReason: string,
): { readonly status: TaskStatus; readonly blockedReason?: string } | null {
  if (picked === current) return null;
  return picked === "blocked"
    ? { status: picked, blockedReason: blockedReason.trim() }
    : { status: picked };
}
