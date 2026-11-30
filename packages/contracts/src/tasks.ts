import * as Schema from "effect/Schema";

import {
  ForwardCompatibleArray,
  IsoDateTime,
  ProjectId,
  TaskId,
  ThreadId,
  TrimmedNonEmptyString,
} from "./baseSchemas.ts";

export const TaskPriority = Schema.Literals(["critical", "high", "medium", "low"]);
export type TaskPriority = typeof TaskPriority.Type;

export const TaskStatus = Schema.Literals([
  "backlog",
  "todo",
  "in_progress",
  "in_review",
  "blocked",
  "completed",
  "cancelled",
  "failed",
]);
export type TaskStatus = typeof TaskStatus.Type;

/** Where a task sits in its agent's plan, so planning tasks group together. */
export const TaskPhase = Schema.Literals([
  "planning",
  "implementation",
  "testing",
  "review",
  "completion",
  "unscheduled",
]);
export type TaskPhase = typeof TaskPhase.Type;

/** Who performed a change, as far as the server knows. */
export const TaskActor = Schema.Struct({
  type: Schema.Literals(["user", "agent", "system"]),
  id: Schema.optional(TrimmedNonEmptyString),
  label: Schema.optional(TrimmedNonEmptyString),
});
export type TaskActor = typeof TaskActor.Type;

export const TaskUpdateKind = Schema.Literals([
  "created",
  "status",
  "assignment",
  "progress",
  "note",
  "artifact",
  "blocker",
]);
export type TaskUpdateKind = typeof TaskUpdateKind.Type;

/**
 * One execution event. Streamed to clients, so the message stays short: it is
 * a statement about what happened, not a log line.
 */
export const TaskUpdate = Schema.Struct({
  id: TaskId,
  at: IsoDateTime,
  actor: TaskActor,
  kind: TaskUpdateKind,
  message: TrimmedNonEmptyString,
  /** Present on a `status` update: the status that was entered. */
  status: Schema.optional(TaskStatus),
  /** Present on a `progress` update. */
  progress: Schema.optional(Schema.Int.check(Schema.isBetween({ minimum: 0, maximum: 100 }))),
});
export type TaskUpdate = typeof TaskUpdate.Type;

/** A deliverable an agent produced while working a task. */
export const TaskArtifact = Schema.Struct({
  label: TrimmedNonEmptyString,
  /** Repo-relative path, or a bare label when the artifact has no file. */
  path: Schema.optional(TrimmedNonEmptyString),
  url: Schema.optional(TrimmedNonEmptyString),
});
export type TaskArtifact = typeof TaskArtifact.Type;

/** What must hold for a task to count as done. An agent does not self-certify these. */
export const TaskCriterion = Schema.Struct({
  label: TrimmedNonEmptyString,
  satisfied: Schema.Boolean,
});
export type TaskCriterion = typeof TaskCriterion.Type;

/**
 * How a task sits in time. Kept apart from `status` so a task can be scheduled
 * without being running, or running without a promised end. A task with neither
 * bound is `unscheduled` and lands in the side panel, never in the grid.
 */
export const TaskSchedulingType = Schema.Literals(["unscheduled", "fixed_window", "all_day"]);
export type TaskSchedulingType = typeof TaskSchedulingType.Type;

export const MAX_TASK_DEPTH = 8;

/**
 * One unit of an agent's work. Subtasks are tasks whose `parentTaskId` points
 * here, so a plan is a tree of these rather than a nested payload.
 */
export const Task = Schema.Struct({
  id: TaskId,
  projectId: ProjectId,
  title: TrimmedNonEmptyString,
  description: Schema.String,
  status: TaskStatus,
  priority: TaskPriority,
  phase: TaskPhase,
  /** Repo-relative-ish ordering within a parent; the server keeps it dense. */
  sortIndex: Schema.Int.check(Schema.isGreaterThanOrEqualTo(0)),
  parentTaskId: Schema.optional(TaskId),
  /** The agent label, not a provider id: the user reads names, not adapter keys. */
  assignedAgent: Schema.optional(TrimmedNonEmptyString),
  /** The thread doing the work, when the task is tied to one. */
  threadId: Schema.optional(ThreadId),
  dependencies: ForwardCompatibleArray(TaskId),
  artifacts: ForwardCompatibleArray(TaskArtifact),
  criteria: ForwardCompatibleArray(TaskCriterion),
  expectedOutput: Schema.optional(TrimmedNonEmptyString),
  /** Why the task cannot proceed. Required by the server when status is `blocked`. */
  blockedReason: Schema.optionalKey(Schema.String),
  progress: Schema.optional(Schema.Int.check(Schema.isBetween({ minimum: 0, maximum: 100 }))),
  dueAt: Schema.optional(IsoDateTime),
  /** Scheduling metadata. Absent means the task has no place in the calendar yet. */
  scheduledStart: Schema.optional(IsoDateTime),
  scheduledEnd: Schema.optional(IsoDateTime),
  /** IANA zone the window was authored in, so an all-day task stays on the right date. */
  timezone: Schema.optional(TrimmedNonEmptyString),
  schedulingType: Schema.optional(TaskSchedulingType),
  createdAt: IsoDateTime,
  startedAt: Schema.optional(IsoDateTime),
  completedAt: Schema.optional(IsoDateTime),
  updatedAt: IsoDateTime,
  createdBy: TaskActor,
  updatedBy: TaskActor,
  updates: ForwardCompatibleArray(TaskUpdate),
});
export type Task = typeof Task.Type;

/** The list carries the newest updates; the detail read carries all of them. */
export const TASK_LIST_UPDATE_LIMIT = 50;

export const TaskListInput = Schema.Struct({
  projectId: ProjectId,
  /** Omit for the whole project; set to see one agent's list. */
  assignedAgent: Schema.optional(TrimmedNonEmptyString),
  /** Omit for every status; set to narrow the board. */
  statuses: Schema.optional(ForwardCompatibleArray(TaskStatus)),
});
export type TaskListInput = typeof TaskListInput.Type;

export const TaskListResult = Schema.Struct({
  tasks: ForwardCompatibleArray(Task),
});
export type TaskListResult = typeof TaskListResult.Type;

export const TaskDetailInput = Schema.Struct({
  id: TaskId,
});
export type TaskDetailInput = typeof TaskDetailInput.Type;

export const TaskDetailResult = Schema.Struct({
  task: Task,
  /** Children, so a detail view can expand without a second read. */
  children: ForwardCompatibleArray(Task),
  /** Tasks that must finish first, resolved for display. */
  dependencies: ForwardCompatibleArray(Task),
});
export type TaskDetailResult = typeof TaskDetailResult.Type;

/**
 * A calendar reads one window at a time, so the query is an overlap test rather
 * than a full project read. A task with no window is never in the grid; it is
 * returned separately for the unscheduled panel.
 */
export const TaskCalendarInput = Schema.Struct({
  projectId: ProjectId,
  windowStart: IsoDateTime,
  windowEnd: IsoDateTime,
  /** Also return tasks that have no scheduling window. */
  includeUnscheduled: Schema.optional(Schema.Boolean),
});
export type TaskCalendarInput = typeof TaskCalendarInput.Type;

export const TaskCalendarResult = Schema.Struct({
  /** Tasks whose scheduling window overlaps the requested range. */
  scheduled: ForwardCompatibleArray(Task),
  /** Tasks with no scheduling window, when asked for. */
  unscheduled: ForwardCompatibleArray(Task),
});
export type TaskCalendarResult = typeof TaskCalendarResult.Type;

/** A shared write shape. Omitted fields keep their stored value. */
export const TaskWriteInput = Schema.Struct({
  title: Schema.optional(TrimmedNonEmptyString),
  description: Schema.optional(Schema.String),
  priority: Schema.optional(TaskPriority),
  phase: Schema.optional(TaskPhase),
  parentTaskId: Schema.optional(TaskId),
  assignedAgent: Schema.optional(Schema.NullOr(TrimmedNonEmptyString)),
  threadId: Schema.optional(ThreadId),
  dependencies: Schema.optional(ForwardCompatibleArray(TaskId)),
  artifacts: Schema.optional(ForwardCompatibleArray(TaskArtifact)),
  criteria: Schema.optional(ForwardCompatibleArray(TaskCriterion)),
  expectedOutput: Schema.optional(Schema.NullOr(TrimmedNonEmptyString)),
  dueAt: Schema.optional(Schema.NullOr(IsoDateTime)),
  /** Scheduling metadata. Null clears a window and returns the task to unscheduled. */
  scheduledStart: Schema.optional(Schema.NullOr(IsoDateTime)),
  scheduledEnd: Schema.optional(Schema.NullOr(IsoDateTime)),
  timezone: Schema.optional(Schema.NullOr(TrimmedNonEmptyString)),
  schedulingType: Schema.optional(TaskSchedulingType),
  sortIndex: Schema.optional(Schema.Int.check(Schema.isGreaterThanOrEqualTo(0))),
  actor: Schema.optional(TaskActor),
});
export type TaskWriteInput = typeof TaskWriteInput.Type;

export const TaskCreateInput = Schema.Struct({
  id: Schema.optional(TaskId),
  projectId: ProjectId,
  title: TrimmedNonEmptyString,
  description: Schema.optional(Schema.String),
  priority: Schema.optional(TaskPriority),
  phase: Schema.optional(TaskPhase),
  parentTaskId: Schema.optional(TaskId),
  assignedAgent: Schema.optional(TrimmedNonEmptyString),
  threadId: Schema.optional(ThreadId),
  dependencies: Schema.optional(ForwardCompatibleArray(TaskId)),
  criteria: Schema.optional(ForwardCompatibleArray(TaskCriterion)),
  expectedOutput: Schema.optional(TrimmedNonEmptyString),
  dueAt: Schema.optional(IsoDateTime),
  scheduledStart: Schema.optional(IsoDateTime),
  scheduledEnd: Schema.optional(IsoDateTime),
  timezone: Schema.optional(TrimmedNonEmptyString),
  schedulingType: Schema.optional(TaskSchedulingType),
  sortIndex: Schema.optional(Schema.Int.check(Schema.isGreaterThanOrEqualTo(0))),
  status: Schema.optional(TaskStatus),
  actor: Schema.optional(TaskActor),
});
export type TaskCreateInput = typeof TaskCreateInput.Type;

export const TaskUpdateInput = Schema.Struct({
  id: TaskId,
  requireExisting: Schema.optional(Schema.Boolean).annotate({
    description:
      "Reject the write if the task no longer exists, for edits based on an earlier read.",
  }),
  ...TaskWriteInput.fields,
});
export type TaskUpdateInput = typeof TaskUpdateInput.Type;

export const TaskStatusInput = Schema.Struct({
  id: TaskId,
  status: TaskStatus,
  blockedReason: Schema.optional(Schema.String).annotate({
    description: "Required when status is `blocked`, ignored otherwise.",
  }),
  progress: Schema.optional(Schema.Int.check(Schema.isBetween({ minimum: 0, maximum: 100 }))),
  actor: Schema.optional(TaskActor),
});
export type TaskStatusInput = typeof TaskStatusInput.Type;

export const TaskAssignmentInput = Schema.Struct({
  id: TaskId,
  assignedAgent: Schema.NullOr(TrimmedNonEmptyString),
  actor: Schema.optional(TaskActor),
});
export type TaskAssignmentInput = typeof TaskAssignmentInput.Type;

export const TaskUpdateActionInput = Schema.Struct({
  id: TaskId,
  kind: TaskUpdateKind,
  message: TrimmedNonEmptyString,
  progress: Schema.optional(Schema.Int.check(Schema.isBetween({ minimum: 0, maximum: 100 }))),
  status: Schema.optional(TaskStatus),
  artifact: Schema.optional(TaskArtifact),
  actor: Schema.optional(TaskActor),
});
export type TaskUpdateActionInput = typeof TaskUpdateActionInput.Type;

export const TaskDeleteInput = Schema.Struct({
  id: TaskId,
  /** Also remove the subtree below the task, not just the task itself. */
  cascade: Schema.optional(Schema.Boolean),
});
export type TaskDeleteInput = typeof TaskDeleteInput.Type;

export const TaskMutationResult = Schema.Struct({ task: Task });
export type TaskMutationResult = typeof TaskMutationResult.Type;

export const TaskDeleteResult = Schema.Struct({
  id: TaskId,
  /** How many descendants a cascade delete removed. */
  removed: Schema.Int.check(Schema.isGreaterThanOrEqualTo(0)),
});
export type TaskDeleteResult = typeof TaskDeleteResult.Type;

export class TaskError extends Schema.TaggedError<TaskError>()("TaskError", {
  message: Schema.String,
  taskId: Schema.optional(TaskId),
  cause: Schema.optional(Schema.Defect()),
}) {}
