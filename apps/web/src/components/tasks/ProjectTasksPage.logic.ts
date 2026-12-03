import type { Task, TaskStatus } from "@t3tools/contracts";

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
// rejects every other target status when a user sets it.
export const USER_SETTABLE_TASK_STATUSES: ReadonlyArray<TaskStatus> = [
  "todo",
  "blocked",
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
