import type { Task, TaskStatus } from "@t3tools/contracts";
import { TaskStatus as TaskStatusSchema } from "@t3tools/contracts";
import { describe, expect, it } from "vite-plus/test";

import {
  canReopenTask,
  isClosedTaskStatus,
  OPEN_TASK_STATUSES,
  taskBoardCounts,
  taskStatusChange,
  USER_SETTABLE_TASK_STATUSES,
} from "./ProjectTasksPage.logic";

const task = (status: TaskStatus) => ({ status }) as Task;

describe("task board placement", () => {
  it("places every status in an open column or the closed group, never both", () => {
    for (const status of TaskStatusSchema.literals) {
      expect(OPEN_TASK_STATUSES.includes(status)).toBe(!isClosedTaskStatus(status));
    }
    expect(TaskStatusSchema.literals.filter(isClosedTaskStatus)).toEqual([
      "done",
      "cancelled",
      "failed",
    ]);
  });

  it("counts only what the board shows, closed tasks included", () => {
    const tasks = TaskStatusSchema.literals.map(task);
    expect(taskBoardCounts(tasks, OPEN_TASK_STATUSES)).toEqual({ shown: 7, closed: 3 });
    // A status without a column must not be counted as if it were on the board.
    expect(taskBoardCounts(tasks, ["todo", "blocked"])).toEqual({ shown: 5, closed: 3 });
  });

  it("offers reopen for every closed task, since the server only checks the target status", () => {
    expect(TaskStatusSchema.literals.filter(canReopenTask)).toEqual([
      "done",
      "cancelled",
      "failed",
    ]);
  });
});

describe("edit dialog status", () => {
  it("offers a user only what TaskService accepts from a user", () => {
    expect(USER_SETTABLE_TASK_STATUSES).toEqual(["todo", "blocked", "cancelled"]);
  });

  it("sends no status change when an agent-owned status was left alone", () => {
    expect(taskStatusChange("in_progress", "in_progress", "")).toBeNull();
    expect(taskStatusChange("blocked", "blocked", "waiting on api")).toBeNull();
  });

  it("carries the trimmed blocker reason only into a move to blocked", () => {
    expect(taskStatusChange("in_review", "blocked", "  waiting on api ")).toEqual({
      status: "blocked",
      blockedReason: "waiting on api",
    });
    expect(taskStatusChange("cancelled", "todo", "stale reason")).toEqual({ status: "todo" });
  });
});
