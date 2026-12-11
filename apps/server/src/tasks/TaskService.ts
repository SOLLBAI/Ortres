import {
  Task,
  TaskId,
  MAX_TASK_DEPTH,
  ProjectId,
  TASK_LIST_MAX_LIMIT,
  TASK_LIST_UPDATE_LIMIT,
  type TaskActor,
  type TaskArtifact,
  type TaskAssignmentInput,
  type TaskClaimInput,
  type TaskConfirmInput,
  type TaskCriterion,
  type TaskCreateInput,
  type TaskDetailInput,
  type TaskDetailResult,
  type TaskDeleteInput,
  type TaskDeleteResult,
  type TaskListInput,
  type TaskListResult,
  type TaskMutationResult,
  type TaskPhase,
  type TaskPriority,
  TaskError,
  type TaskStatus,
  type TaskStatusInput,
  type TaskUpdate,
  type TaskUpdateActionInput,
  type TaskUpdateInput,
  type TaskUpdateKind,
  type TaskSchedulingType,
} from "@ortres/contracts";
import * as Context from "effect/Context";
import * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as PubSub from "effect/PubSub";
import * as Schema from "effect/Schema";
import * as SecureRandom from "effect/crypto/SecureRandom";
import * as Stream from "effect/Stream";
import * as SqlClient from "effect/sql/SqlClient";

import { buildTaskRollups } from "./taskRollup.ts";

type TaskRow = {
  task_id: string;
  project_id: string;
  title: string;
  description: string;
  status: string;
  priority: string;
  phase: string;
  sort_index: number;
  parent_task_id: string | null;
  team_id: string | null;
  requires_confirmation: number;
  confirmed_at: string | null;
  needs_user: number;
  assigned_agent: string | null;
  thread_id: string | null;
  dependencies_json: string;
  artifacts_json: string;
  criteria_json: string;
  expected_output: string | null;
  blocked_reason: string | null;
  progress: number | null;
  due_at: string | null;
  scheduled_start: string | null;
  scheduled_end: string | null;
  timezone: string | null;
  scheduling_type: string;
  created_at: string;
  started_at: string | null;
  completed_at: string | null;
  updated_at: string;
  created_by_json: string;
  updated_by_json: string;
};

type TaskUpdateRow = {
  update_id: string;
  task_id: string;
  at: string;
  actor_json: string;
  kind: string;
  message: string;
  status: string | null;
  progress: number | null;
};

const UserActor: TaskActor = { type: "user" };

/**
 * A person can move a task by hand without pretending the work happened.
 * `in_progress`, `in_review` and `failed` belong to execution, so only an
 * agent's own status change may enter them.
 */
const MANUAL_STATUSES: ReadonlySet<TaskStatus> = new Set(["todo", "blocked", "cancelled"]);

/**
 * Database failures are defects; a refusal stays a `TaskError` so its message
 * reaches the caller instead of a generic internal error.
 */
const isTaskError = Schema.is(TaskError);
const dieUnlessRefused = <A, E, R>(self: Effect.Effect<A, E, R>) =>
  Effect.catchIf(
    self,
    (error): error is Exclude<E, TaskError> => !isTaskError(error),
    (error) => Effect.die(error),
  );

const TaskActorSchema = Schema.Struct({
  type: Schema.Literals(["user", "agent", "system"]),
  id: Schema.optional(Schema.String),
  label: Schema.optional(Schema.String),
});

const TaskArtifactSchema = Schema.Struct({
  label: Schema.String,
  path: Schema.optional(Schema.String),
  url: Schema.optional(Schema.String),
});

const TaskCriterionSchema = Schema.Struct({
  label: Schema.String,
  satisfied: Schema.Boolean,
});

/** `kind` is an open string, so an unknown value added later still decodes. */
const TaskUpdateSchema = Schema.Struct({
  id: Schema.String,
  at: Schema.String,
  actor: TaskActorSchema,
  kind: Schema.String,
  message: Schema.String,
  status: Schema.optional(Schema.String),
  progress: Schema.optional(Schema.Int),
});

const decodeActorJson = Schema.decodeUnknownOption(TaskActorSchema);
const decodeArtifactsJson = Schema.decodeUnknownOption(Schema.Array(TaskArtifactSchema));
const decodeCriteriaJson = Schema.decodeUnknownOption(Schema.Array(TaskCriterionSchema));

/** A JSON column that survives a schema change: broken or unknown values fall back. */
const fromJson = <A>(
  decode: (input: unknown) => Option.Option<A>,
  raw: string | null,
  fallback: A,
): A => {
  if (raw === null || raw === "") return fallback;
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    return fallback;
  }
  return Option.getOrElse(decode(parsed), () => fallback);
};

/** Timestamps are ISO strings in the column, read through Effect's clock. */
const nowIso = Effect.map(DateTime.now, DateTime.formatIso);

/** Compiled once: building a decoder inside a call rebuilds it on every row. */
const decodeTaskRow = Schema.decodeSync(Task);
const decodeUpdateRowValue = Schema.decodeOption(TaskUpdateSchema);

/** One row, its dependencies, and its updates. */
const decodeRow = (
  row: TaskRow,
  dependencies: ReadonlyArray<TaskId>,
  updates: ReadonlyArray<TaskUpdate>,
): Task =>
  decodeTaskRow({
    id: TaskId.make(row.task_id),
    projectId: ProjectId.make(row.project_id),
    title: row.title,
    description: row.description,
    status: row.status as TaskStatus,
    priority: row.priority as TaskPriority,
    phase: row.phase as TaskPhase,
    sortIndex: row.sort_index,
    ...(row.parent_task_id === null ? {} : { parentTaskId: TaskId.make(row.parent_task_id) }),
    ...(row.team_id === null ? {} : { teamId: row.team_id }),
    ...(row.requires_confirmation === 0 ? {} : { requiresConfirmation: true }),
    ...(row.confirmed_at === null ? {} : { confirmedAt: row.confirmed_at }),
    ...(row.needs_user === 0 ? {} : { needsUser: true }),
    ...(row.assigned_agent === null ? {} : { assignedAgent: row.assigned_agent }),
    ...(row.thread_id === null ? {} : { threadId: row.thread_id }),
    dependencies,
    artifacts: fromJson(decodeArtifactsJson, row.artifacts_json, [] as ReadonlyArray<TaskArtifact>),
    criteria: fromJson(decodeCriteriaJson, row.criteria_json, [] as ReadonlyArray<TaskCriterion>),
    ...(row.expected_output === null ? {} : { expectedOutput: row.expected_output }),
    ...(row.blocked_reason === null ? {} : { blockedReason: row.blocked_reason }),
    ...(row.progress === null ? {} : { progress: row.progress }),
    ...(row.due_at === null ? {} : { dueAt: row.due_at }),
    ...(row.scheduled_start === null ? {} : { scheduledStart: row.scheduled_start }),
    ...(row.scheduled_end === null ? {} : { scheduledEnd: row.scheduled_end }),
    ...(row.timezone === null ? {} : { timezone: row.timezone }),
    schedulingType: row.scheduling_type as TaskSchedulingType,
    createdAt: row.created_at,
    ...(row.started_at === null ? {} : { startedAt: row.started_at }),
    ...(row.completed_at === null ? {} : { completedAt: row.completed_at }),
    updatedAt: row.updated_at,
    createdBy: fromJson(decodeActorJson, row.created_by_json, UserActor),
    updatedBy: fromJson(decodeActorJson, row.updated_by_json, UserActor),
    updates,
  }) as unknown as Task;

/** One update row, decoded as its own value so a bad row never throws. */
const decodeUpdateRow = (row: TaskUpdateRow): TaskUpdate =>
  Option.getOrElse(
    decodeUpdateRowValue({
      id: TaskId.make(row.update_id),
      at: row.at,
      actor: fromJson(decodeActorJson, row.actor_json, UserActor),
      kind: row.kind,
      message: row.message,
      ...(row.status === null ? {} : { status: row.status }),
      ...(row.progress === null ? {} : { progress: row.progress }),
    }),
    () => ({
      id: TaskId.make(row.update_id),
      at: row.at,
      actor: UserActor,
      kind: "note",
      message: row.message,
    }),
  ) as unknown as TaskUpdate;

export class TaskService extends Context.Service<
  TaskService,
  {
    readonly list: (input: TaskListInput) => Effect.Effect<TaskListResult, TaskError>;
    readonly subscribeList: (input: TaskListInput) => Stream.Stream<TaskListResult, TaskError>;
    readonly detail: (input: TaskDetailInput) => Effect.Effect<TaskDetailResult, TaskError>;
    readonly create: (input: TaskCreateInput) => Effect.Effect<TaskMutationResult, TaskError>;
    readonly update: (input: TaskUpdateInput) => Effect.Effect<TaskMutationResult, TaskError>;
    readonly setStatus: (input: TaskStatusInput) => Effect.Effect<TaskMutationResult, TaskError>;
    readonly claim: (input: TaskClaimInput) => Effect.Effect<TaskMutationResult, TaskError>;
    readonly confirm: (input: TaskConfirmInput) => Effect.Effect<TaskMutationResult, TaskError>;
    readonly assign: (input: TaskAssignmentInput) => Effect.Effect<TaskMutationResult, TaskError>;
    readonly addUpdate: (
      input: TaskUpdateActionInput,
    ) => Effect.Effect<TaskMutationResult, TaskError>;
    readonly delete: (input: TaskDeleteInput) => Effect.Effect<TaskDeleteResult, TaskError>;
  }
>()("ortres/tasks/TaskService") {}

export const layer = Layer.effect(
  TaskService,
  Effect.gen(function* () {
    const sql = yield* SqlClient.SqlClient;
    const random = yield* SecureRandom.SecureRandom;

    // Keyed by project: a write in one project must not re-send another project's list.
    const changes = yield* PubSub.unbounded<ProjectId>();
    const notifyProject = (projectId: ProjectId) => PubSub.publish(changes, projectId);

    const taskError = (message: string, taskId?: TaskId, cause?: unknown) =>
      TaskError.make({
        message,
        ...(taskId ? { taskId } : {}),
        ...(cause === undefined ? {} : { cause }),
      });

    const encodeJson = (value: unknown): string => JSON.stringify(value);

    /** The keyset position of one page's last task; opaque to callers. */
    const encodeCursor = (row: TaskRow): string =>
      JSON.stringify([row.sort_index, row.created_at, row.task_id]);
    const decodeCursor = (cursor: string): readonly [number, string, string] | null => {
      try {
        const parsed: unknown = JSON.parse(cursor);
        if (
          Array.isArray(parsed) &&
          typeof parsed[0] === "number" &&
          typeof parsed[1] === "string" &&
          typeof parsed[2] === "string"
        ) {
          return [parsed[0], parsed[1], parsed[2]] as const;
        }
      } catch {
        return null;
      }
      return null;
    };

    /**
     * One bounded page: filters in SQL, updates windowed per task, rollups over
     * every project row so paging never changes a parent's totals.
     */
    const readProjectPage = Effect.fn("TaskService.readProjectPage")(function* (
      input: TaskListInput,
    ) {
      const limit = Math.min(input.limit ?? TASK_LIST_MAX_LIMIT, TASK_LIST_MAX_LIMIT);
      const updatesPerTask = Math.min(
        input.updatesPerTask ?? TASK_LIST_UPDATE_LIMIT,
        TASK_LIST_UPDATE_LIMIT,
      );
      const cursor = input.cursor === undefined ? null : decodeCursor(input.cursor);
      const statuses =
        input.statuses === undefined || input.statuses.length === 0 ? null : input.statuses;

      const rows = yield* sql<TaskRow>`
          SELECT * FROM agent_tasks
          WHERE project_id = ${input.projectId}
            ${input.assignedAgent === undefined ? sql`` : sql`AND assigned_agent = ${input.assignedAgent}`}
            ${input.parentTaskId === undefined ? sql`` : sql`AND parent_task_id = ${input.parentTaskId}`}
            ${input.teamId === undefined ? sql`` : sql`AND team_id = ${input.teamId}`}
            ${statuses === null ? sql`` : sql`AND status IN (${sql.join(", ", false)(statuses.map((status) => sql`${status}`))})`}
            ${cursor === null ? sql`` : sql`AND (sort_index > ${cursor[0]} OR (sort_index = ${cursor[0]} AND (created_at > ${cursor[1]} OR (created_at = ${cursor[1]} AND task_id > ${cursor[2]}))))`}
          ORDER BY sort_index ASC, created_at ASC, task_id ASC
          LIMIT ${limit + 1}
        `;

      if (rows.length === 0) return { tasks: [] as ReadonlyArray<Task>, nextCursor: undefined };

      const pageRows = rows.slice(0, limit);
      const hasMore = rows.length > limit;
      const nextCursor =
        hasMore && pageRows.length > 0 ? encodeCursor(pageRows[pageRows.length - 1]!) : undefined;

      const dependencies = new Map<string, ReadonlyArray<TaskId>>();
      if (pageRows.length > 0) {
        const dependencyRows = yield* sql<{ task_id: string; depends_on_task_id: string }>`
            SELECT d.task_id AS task_id, d.depends_on_task_id AS depends_on_task_id
            FROM agent_task_dependencies d
            JOIN agent_tasks t ON t.task_id = d.task_id
            WHERE t.project_id = ${input.projectId}
          `;
        for (const row of dependencyRows) {
          dependencies.set(row.task_id, [
            ...(dependencies.get(row.task_id) ?? []),
            TaskId.make(row.depends_on_task_id),
          ]);
        }
      }

      const updates = new Map<string, ReadonlyArray<TaskUpdate>>();
      if (updatesPerTask > 0) {
        const updateRows = yield* sql<TaskUpdateRow & { rid: number }>`
            SELECT * FROM (
              SELECT u.*, u.rowid AS rid,
                     ROW_NUMBER() OVER (PARTITION BY u.task_id ORDER BY u.at DESC, u.rowid DESC) AS rn
              FROM agent_task_updates u
              JOIN agent_tasks t ON t.task_id = u.task_id
              WHERE t.project_id = ${input.projectId}
            ) WHERE rn <= ${updatesPerTask}
            ORDER BY at ASC, rid ASC
          `;
        for (const row of updateRows) {
          updates.set(row.task_id, [...(updates.get(row.task_id) ?? []), decodeUpdateRow(row)]);
        }
      }

      // Rollup inputs for the whole project, so filtering and paging the list
      // never changes what a parent reports about its parts.
      const rollupRows = yield* sql<{
        task_id: string;
        parent_task_id: string | null;
        status: string;
        needs_user: number;
        requires_confirmation: number;
        confirmed_at: string | null;
      }>`
          SELECT task_id, parent_task_id, status, needs_user, requires_confirmation, confirmed_at
          FROM agent_tasks WHERE project_id = ${input.projectId}
        `;
      const rollupSources = rollupRows.map((row) => ({
        id: TaskId.make(row.task_id),
        ...(row.parent_task_id === null ? {} : { parentTaskId: TaskId.make(row.parent_task_id) }),
        status: row.status as TaskStatus,
        ...(row.needs_user === 0 ? {} : { needsUser: true }),
        ...(row.requires_confirmation === 0 ? {} : { requiresConfirmation: true }),
        ...(row.confirmed_at === null ? {} : { confirmedAt: row.confirmed_at }),
      }));
      const rollups = buildTaskRollups(rollupSources);

      const tasks = pageRows.map((row) => {
        const task = decodeRow(
          row,
          dependencies.get(row.task_id) ?? [],
          updates.get(row.task_id) ?? [],
        );
        const rollup = rollups.get(row.task_id);
        return rollup === undefined ? task : { ...task, rollup };
      });
      return { tasks, nextCursor };
    }, Effect.orDie);

    const findRow = Effect.fn("TaskService.findRow")(function* (id: TaskId) {
      const rows = yield* sql<TaskRow>`SELECT * FROM agent_tasks WHERE task_id = ${id}`;
      return rows[0] ?? null;
    }, Effect.orDie);

    /** Depth from the row, so an over-deep nest is refused. */
    const depthBelow = Effect.fn("TaskService.depthBelow")(function* (row: TaskRow) {
      let depth = 0;
      let parentId = row.parent_task_id;
      const seen = new Set<string>([row.task_id]);
      while (parentId !== null && depth < MAX_TASK_DEPTH) {
        const parent = yield* findRow(TaskId.make(parentId));
        // A cycle would otherwise walk forever; stop so the caller refuses.
        if (parent === null || seen.has(parent.task_id)) return MAX_TASK_DEPTH;
        seen.add(parent.task_id);
        depth += 1;
        parentId = parent.parent_task_id;
      }
      return depth;
    }, Effect.orDie);

    const readDependenciesOf = Effect.fn("TaskService.readDependenciesOf")(function* (id: TaskId) {
      const rows = yield* sql<{ depends_on_task_id: string }>`
          SELECT depends_on_task_id FROM agent_task_dependencies WHERE task_id = ${id}
        `;
      return rows.map((row) => TaskId.make(row.depends_on_task_id));
    }, Effect.orDie);

    /** Children's progress, for a write that returns one task rather than a project. */
    const readRollupOf = Effect.fn("TaskService.readRollupOf")(function* (row: TaskRow) {
      const rows = yield* sql<{
        total: number;
        done: number;
        cancelled: number;
        needs: number;
      }>`
          SELECT
            COUNT(*) AS total,
            COALESCE(SUM(CASE WHEN status = 'done' THEN 1 ELSE 0 END), 0) AS done,
            COALESCE(SUM(CASE WHEN status = 'cancelled' THEN 1 ELSE 0 END), 0) AS cancelled,
            COALESCE(SUM(CASE WHEN needs_user = 1 AND status NOT IN ('done', 'cancelled', 'failed')
              THEN 1 ELSE 0 END), 0) AS needs
          FROM agent_tasks WHERE parent_task_id = ${row.task_id}
        `;
      const counts = rows[0];
      if (counts === undefined) return undefined;
      const parentAwaitingConfirmation =
        row.requires_confirmation === 1 &&
        row.confirmed_at === null &&
        row.status !== "done" &&
        row.status !== "cancelled";
      if (counts.total === 0) {
        if (row.requires_confirmation !== 1) return undefined;
        return {
          partsTotal: 0,
          partsDone: 0,
          partsCancelled: 0,
          needsDecision: false,
          awaitingConfirmation: parentAwaitingConfirmation,
        };
      }
      return {
        partsTotal: counts.total,
        partsDone: counts.done,
        partsCancelled: counts.cancelled,
        needsDecision: counts.needs > 0,
        awaitingConfirmation:
          parentAwaitingConfirmation && counts.done + counts.cancelled === counts.total,
      };
    }, Effect.orDie);

    /**
     * Re-reads the task so a write returns exactly what a subscriber then sees.
     * `fullHistory` returns every update (the detail read); otherwise the
     * newest TASK_LIST_UPDATE_LIMIT, matching the list bound.
     */
    const requireTask = Effect.fn("TaskService.requireTask")(function* (
      id: TaskId,
      fullHistory = false,
    ) {
      const row = yield* findRow(id);
      if (row === null) return yield* taskError("That task no longer exists.", id);
      const dependencies = yield* readDependenciesOf(id);
      const updateRows = yield* sql<TaskUpdateRow>`
          SELECT * FROM agent_task_updates WHERE task_id = ${id} ORDER BY at ASC, rowid ASC
        `;
      const updates = updateRows.map(decodeUpdateRow) as ReadonlyArray<TaskUpdate>;
      const task = decodeRow(
        row,
        dependencies,
        fullHistory ? updates : updates.slice(-TASK_LIST_UPDATE_LIMIT),
      );
      const rollup = yield* readRollupOf(row);
      return rollup === undefined
        ? task
        : {
            ...task,
            rollup: {
              partsTotal: rollup.partsTotal,
              partsDone: rollup.partsDone,
              needsDecision: rollup.needsDecision,
              awaitingConfirmation: rollup.awaitingConfirmation,
            },
          };
    }, dieUnlessRefused);

    const recordUpdate = Effect.fn("TaskService.recordUpdate")(function* (
      id: TaskId,
      entry: {
        readonly kind: TaskUpdateKind;
        readonly message: string;
        readonly actor: TaskActor;
        readonly status?: string;
        readonly progress?: number;
      },
    ) {
      const updateId = TaskId.make(`task-update:${yield* random.uuidV4()}`);
      yield* sql`
          INSERT INTO agent_task_updates (update_id, task_id, at, actor_json, kind, message, status, progress)
          VALUES (${updateId}, ${id}, ${yield* nowIso}, ${encodeJson(entry.actor)}, ${entry.kind},
                  ${entry.message}, ${entry.status ?? null}, ${entry.progress ?? null})
        `;
    }, Effect.orDie);

    /**
     * The lifecycle rules every status entry shares, read from the task's
     * current state. Creation runs them before the row exists, so it passes the
     * prospective values instead.
     */
    const checkStatusEntry = Effect.fn("TaskService.checkStatusEntry")(function* (
      id: TaskId,
      status: TaskStatus,
      actor: TaskActor,
      context: {
        readonly blockedReason?: string;
        readonly existingBlockedReason?: string | null;
        readonly requiresConfirmation?: boolean;
        readonly confirmedAt?: string | null;
        readonly rollup?: {
          readonly partsTotal: number;
          readonly partsDone: number;
          readonly partsCancelled: number;
        };
      },
    ) {
      // A person may only move a task sideways; only an agent can enter the
      // execution states, so a hand edit never claims the work is done.
      if (actor.type === "user" && !MANUAL_STATUSES.has(status)) {
        return yield* taskError(
          `Only the agent working the task can move it to ${status.replace(/_/g, " ")}.`,
          id,
        );
      }

      if (status === "blocked") {
        // An existing reason carries over when the block is re-reported.
        if ((context.blockedReason ?? context.existingBlockedReason ?? "") === "") {
          return yield* taskError("A blocked task needs a reason.", id);
        }
      }

      if (status === "done") {
        // Finishing a part is the agent's call; closing a backlog item is the
        // user's confirmation, or a coordinator's call when none is required.
        if (actor.type === "user") {
          return yield* taskError(
            "Confirm the backlog item instead of marking it done by hand.",
            id,
          );
        }
        if (
          context.rollup !== undefined &&
          context.rollup.partsDone + context.rollup.partsCancelled < context.rollup.partsTotal
        ) {
          return yield* taskError("Every part has to be done or cancelled first.", id);
        }
        if (context.requiresConfirmation === true && (context.confirmedAt ?? null) === null) {
          return yield* taskError("This task is waiting for the user to confirm it.", id);
        }
      }
    }, dieUnlessRefused);

    /**
     * Validates a status entry against the row and returns the column values
     * the change writes, without writing anything, so a refused entry leaves
     * no partial write behind.
     */
    const statusChangeFor = Effect.fn("TaskService.statusChangeFor")(function* (
      row: TaskRow,
      id: TaskId,
      status: TaskStatus,
      actor: TaskActor,
      options: { readonly blockedReason?: string; readonly progress?: number },
    ) {
      const rollup = status === "done" ? yield* readRollupOf(row) : undefined;
      yield* checkStatusEntry(id, status, actor, {
        ...(options.blockedReason === undefined ? {} : { blockedReason: options.blockedReason }),
        existingBlockedReason: row.blocked_reason,
        requiresConfirmation: row.requires_confirmation === 1,
        confirmedAt: row.confirmed_at,
        ...(rollup === undefined ? {} : { rollup }),
      });

      const timestamp = yield* nowIso;
      return {
        status,
        blockedReason: status === "blocked" ? (options.blockedReason ?? row.blocked_reason) : null,
        progress: status === "done" ? 100 : (options.progress ?? row.progress),
        startedAt: status === "in_progress" && row.started_at === null ? timestamp : row.started_at,
        // Only a transition into a terminal state dates it; moving back clears it.
        completedAt: status === "done" || status === "cancelled" ? timestamp : null,
        // Leaving Done reopens the decision: the user has to confirm the finished work again.
        confirmedAt: row.status === "done" && status !== "done" ? null : row.confirmed_at,
        timestamp,
      };
    }, dieUnlessRefused);

    const persistStatus = Effect.fn("TaskService.persistStatus")(function* (
      id: TaskId,
      status: TaskStatus,
      actor: TaskActor,
      options: { readonly blockedReason?: string; readonly progress?: number },
    ) {
      const row = yield* findRow(id);
      if (row === null) return yield* taskError("That task no longer exists.", id);

      const change = yield* statusChangeFor(row, id, status, actor, options);

      const task = yield* sql.withTransaction(
        Effect.gen(function* () {
          yield* sql`UPDATE agent_tasks SET
            status = ${change.status},
            blocked_reason = ${change.blockedReason},
            progress = ${change.progress},
            started_at = ${change.startedAt},
            completed_at = ${change.completedAt},
            confirmed_at = ${change.confirmedAt},
            updated_at = ${change.timestamp},
            updated_by_json = ${encodeJson(actor)}
          WHERE task_id = ${id}`;

          yield* recordUpdate(id, {
            kind: "status",
            message: `Status is now ${status.replace(/_/g, " ")}.`,
            actor,
            status,
            ...(options.progress === undefined ? {} : { progress: options.progress }),
          });

          return yield* requireTask(id);
        }),
      );
      yield* notifyProject(task.projectId);
      return { task };
    }, dieUnlessRefused);

    const setStatus = Effect.fn("TaskService.setStatus")(function* (input: TaskStatusInput) {
      const hasBlockedReason = input.blockedReason !== undefined;
      const hasProgress = input.progress !== undefined;
      const result = yield* persistStatus(
        input.id,
        input.status,
        input.actor ?? UserActor,
        hasBlockedReason || hasProgress
          ? {
              ...(hasBlockedReason ? { blockedReason: input.blockedReason } : {}),
              ...(hasProgress ? { progress: input.progress } : {}),
            }
          : {},
      );
      return result;
    }, dieUnlessRefused);

    /** One team takes a backlog item; a second team cannot start on the same work. */
    const claim = Effect.fn("TaskService.claim")(function* (input: TaskClaimInput) {
      const row = yield* findRow(input.id);
      if (row === null) return yield* taskError("That task no longer exists.", input.id);
      if (row.parent_task_id !== null) {
        return yield* taskError("Only a backlog item can be claimed by a team.", input.id);
      }
      if (row.team_id !== null) {
        if (row.team_id === input.teamId) {
          return { task: yield* requireTask(input.id) };
        }
        return yield* taskError("That backlog item already belongs to another team.", input.id);
      }

      const actor = input.actor ?? UserActor;
      const timestamp = yield* nowIso;
      // The conditional update is the claim: a racing claim that read the same empty
      // team_id changes no row, so only one caller is told it owns the backlog item.
      const task = yield* sql.withTransaction(
        Effect.gen(function* () {
          const changed = yield* sql<{ task_id: string }>`UPDATE agent_tasks SET
              team_id = ${input.teamId},
              updated_at = ${timestamp},
              updated_by_json = ${encodeJson(actor)}
            WHERE task_id = ${input.id} AND (team_id IS NULL OR team_id = ${input.teamId})
            RETURNING task_id`;
          if (changed.length === 0) {
            const current = yield* findRow(input.id);
            return yield* taskError(
              current === null
                ? "That task no longer exists."
                : "That backlog item already belongs to another team.",
              input.id,
            );
          }
          yield* recordUpdate(input.id, {
            kind: "assignment",
            message: `Claimed by team ${input.teamId}.`,
            actor,
          });
          return yield* requireTask(input.id);
        }),
      );
      yield* notifyProject(task.projectId);
      return { task };
    }, dieUnlessRefused);

    /** The user closes a backlog item whose parts are done or cancelled, or which has no parts. */
    const confirm = Effect.fn("TaskService.confirm")(function* (input: TaskConfirmInput) {
      const row = yield* findRow(input.id);
      if (row === null) return yield* taskError("That task no longer exists.", input.id);
      const actor = input.actor ?? UserActor;
      if (actor.type === "agent") {
        return yield* taskError("Only the user can confirm a backlog item.", input.id);
      }
      if (row.requires_confirmation !== 1) {
        return yield* taskError("This task does not wait for confirmation.", input.id);
      }
      const rollup = yield* readRollupOf(row);
      if (rollup !== undefined && rollup.partsDone + rollup.partsCancelled < rollup.partsTotal) {
        return yield* taskError("Every part has to be done or cancelled first.", input.id);
      }
      if (row.status === "done" && row.confirmed_at !== null) {
        return { task: yield* requireTask(input.id) };
      }

      const timestamp = yield* nowIso;
      yield* sql`UPDATE agent_tasks SET
          status = 'done',
          confirmed_at = ${timestamp},
          completed_at = ${timestamp},
          progress = 100,
          updated_at = ${timestamp},
          updated_by_json = ${encodeJson(actor)}
        WHERE task_id = ${input.id}`;
      yield* recordUpdate(input.id, {
        kind: "status",
        message: "Confirmed and marked done.",
        actor,
        status: "done",
      });
      const task = yield* requireTask(input.id);
      yield* notifyProject(task.projectId);
      return { task };
    }, dieUnlessRefused);

    const list = Effect.fn("TaskService.list")(function* (input: TaskListInput) {
      const page = yield* readProjectPage(input);
      return {
        tasks: page.tasks,
        ...(page.nextCursor === undefined ? {} : { nextCursor: page.nextCursor }),
      };
    });

    const subscribeList = (input: TaskListInput): Stream.Stream<TaskListResult, TaskError> =>
      Stream.unwrap(
        // Subscribe before the read, so a write during it is not lost. Only
        // this project's writes wake the subscriber.
        PubSub.subscribe(changes).pipe(
          Effect.map((subscription) =>
            Stream.concat(
              Stream.fromEffect(list(input)),
              Stream.fromSubscription(subscription).pipe(
                Stream.filter((changedProjectId) => changedProjectId === input.projectId),
                Stream.mapEffect(() => list(input)),
              ),
            ),
          ),
        ),
      );

    const detail = Effect.fn("TaskService.detail")(function* (input: TaskDetailInput) {
      const task = yield* requireTask(input.id, true);
      const childRows = yield* sql<TaskRow>`
        SELECT * FROM agent_tasks WHERE parent_task_id = ${input.id}
        ORDER BY sort_index ASC, created_at ASC
      `;

      const children: Array<Task> = [];
      for (const row of childRows) {
        children.push(yield* requireTask(TaskId.make(row.task_id)));
      }

      // A dependency that was deleted is dropped rather than failing the read.
      const dependencies: Array<Task> = [];
      for (const dependencyId of task.dependencies) {
        const row = yield* findRow(dependencyId);
        if (row !== null) dependencies.push(yield* requireTask(dependencyId));
      }

      return { task, children, dependencies };
    }, dieUnlessRefused);

    const create = Effect.fn("TaskService.create")(function* (input: TaskCreateInput) {
      const id = input.id ?? TaskId.make(`task:${yield* random.uuidV4()}`);
      const actor = input.actor ?? UserActor;
      const status = input.status ?? "todo";

      const parentTaskId = input.parentTaskId;
      if (parentTaskId !== undefined) {
        const parent = yield* findRow(parentTaskId);
        if (parent === null)
          return yield* taskError("That parent task no longer exists.", parentTaskId);
        if (parent.project_id !== input.projectId) {
          return yield* taskError("That parent task belongs to another project.", parentTaskId);
        }
        const parentDepth = yield* depthBelow(parent);
        if (parentDepth + 1 >= MAX_TASK_DEPTH) {
          return yield* taskError("That would nest the subtasks too deeply.", parentTaskId);
        }
      }

      // A created task enters its status the same way an update would, rather
      // than writing a terminal or execution state around the lifecycle rules.
      yield* checkStatusEntry(id, status, actor, {
        requiresConfirmation: input.requiresConfirmation === true,
        confirmedAt: null,
      });

      const timestamp = yield* nowIso;
      const startedAt = status === "in_progress" ? timestamp : null;
      const completedAt = status === "done" || status === "cancelled" ? timestamp : null;

      // Creating in a terminal state must not slip past the same gate persistStatus applies.
      if (status === "done") {
        if (input.requiresConfirmation === true) {
          return yield* taskError("This task is waiting for the user to confirm it.", id);
        }
        if (actor.type === "user") {
          return yield* taskError("Only the agent working the task can move it to done.", id);
        }
      }

      yield* sql`INSERT INTO agent_tasks (
        task_id, project_id, title, description, status, priority, phase, sort_index,
        parent_task_id, team_id, requires_confirmation, confirmed_at, needs_user,
        assigned_agent, thread_id, dependencies_json, artifacts_json, criteria_json,
        expected_output, blocked_reason, progress, due_at, scheduled_start, scheduled_end, timezone,
        scheduling_type, created_at, started_at, completed_at,
        updated_at, created_by_json, updated_by_json
      ) VALUES (
        ${id}, ${input.projectId}, ${input.title}, ${input.description ?? ""}, ${status},
        ${input.priority ?? "medium"}, ${input.phase ?? "unscheduled"}, ${input.sortIndex ?? 0},
        ${parentTaskId ?? null}, ${input.teamId ?? null},
        ${input.requiresConfirmation === true ? 1 : 0}, ${null},
        ${input.needsUser === true ? 1 : 0},
        ${input.assignedAgent ?? null}, ${input.threadId ?? null},
        '[]', '[]', ${encodeJson(input.criteria ?? [])}, ${input.expectedOutput ?? null},
        '', ${status === "done" ? 100 : null}, ${input.dueAt ?? null},
        ${input.scheduledStart ?? null}, ${input.scheduledEnd ?? null},
        ${input.timezone ?? null}, ${input.schedulingType ?? "unscheduled"}, ${timestamp},
        ${startedAt}, ${completedAt}, ${timestamp},
        ${encodeJson(actor)}, ${encodeJson(actor)}
      )`;

      for (const dependencyId of input.dependencies ?? []) {
        yield* sql`
          INSERT OR IGNORE INTO agent_task_dependencies (task_id, depends_on_task_id)
          VALUES (${id}, ${dependencyId})
        `;
      }

      yield* recordUpdate(id, { kind: "created", message: input.title, actor });

      const task = yield* requireTask(id);
      yield* notifyProject(task.projectId);
      return { task };
    }, dieUnlessRefused);

    const update = Effect.fn("TaskService.update")(function* (input: TaskUpdateInput) {
      const row = yield* findRow(input.id);
      if (row === null) return yield* taskError("That task no longer exists.", input.id);
      const actor = input.actor ?? UserActor;

      // Ownership only moves through claim, so an edit cannot quietly take
      // work another team already started.
      if (
        input.teamId !== undefined &&
        input.teamId !== null &&
        row.team_id !== null &&
        input.teamId !== row.team_id
      ) {
        return yield* taskError("That backlog item already belongs to another team.", input.id);
      }

      // A guarded lifecycle: an unblocked or reparented task is checked here.
      const parentTaskId = input.parentTaskId ?? row.parent_task_id;
      if (parentTaskId !== null) {
        const parent = yield* findRow(TaskId.make(parentTaskId));
        if (parent === null) {
          return yield* taskError("That parent task no longer exists.", input.id);
        }
        if (parent.parent_task_id === row.task_id) {
          return yield* taskError("That would make the subtasks a loop.", input.id);
        }
        const parentDepth = yield* depthBelow(parent);
        if (parentDepth + 1 >= MAX_TASK_DEPTH) {
          return yield* taskError("That would nest the subtasks too deeply.", input.id);
        }
      }

      const requestedTeam = input.teamId ?? null;
      const task = yield* sql.withTransaction(
        Effect.gen(function* () {
          // A concurrent claim or edit can own the item between the read and this write.
          const changed = yield* sql<{ task_id: string }>`UPDATE agent_tasks SET
            title = ${input.title ?? row.title},
            description = ${input.description ?? row.description},
            priority = ${input.priority ?? (row.priority as TaskPriority)},
            phase = ${input.phase ?? (row.phase as TaskPhase)},
            sort_index = ${input.sortIndex ?? row.sort_index},
            parent_task_id = ${parentTaskId},
            team_id = ${input.teamId === undefined ? row.team_id : input.teamId},
            requires_confirmation = ${
              input.requiresConfirmation === undefined
                ? row.requires_confirmation
                : input.requiresConfirmation
                  ? 1
                  : 0
            },
            needs_user = ${input.needsUser === undefined ? row.needs_user : input.needsUser ? 1 : 0},
            assigned_agent = ${input.assignedAgent === undefined ? row.assigned_agent : input.assignedAgent},
            thread_id = ${input.threadId ?? row.thread_id},
            expected_output = ${input.expectedOutput === undefined ? row.expected_output : input.expectedOutput},
            due_at = ${input.dueAt === undefined ? row.due_at : input.dueAt},
            scheduled_start = ${input.scheduledStart === undefined ? row.scheduled_start : input.scheduledStart},
            scheduled_end = ${input.scheduledEnd === undefined ? row.scheduled_end : input.scheduledEnd},
            timezone = ${input.timezone === undefined ? row.timezone : input.timezone},
            scheduling_type = ${input.schedulingType ?? row.scheduling_type},
            artifacts_json = ${encodeJson(
              input.artifacts ??
                fromJson(
                  decodeArtifactsJson,
                  row.artifacts_json,
                  [] as ReadonlyArray<TaskArtifact>,
                ),
            )},
            criteria_json = ${encodeJson(
              input.criteria ??
                fromJson(decodeCriteriaJson, row.criteria_json, [] as ReadonlyArray<TaskCriterion>),
            )},
            updated_at = ${yield* nowIso},
            updated_by_json = ${encodeJson(actor)}
          WHERE task_id = ${input.id}
            AND (${requestedTeam} IS NULL OR team_id IS NULL OR team_id = ${requestedTeam})
          RETURNING task_id`;
          if (changed.length === 0) {
            const current = yield* findRow(input.id);
            return yield* taskError(
              current === null
                ? "That task no longer exists."
                : "That backlog item already belongs to another team.",
              input.id,
            );
          }

          if (input.dependencies !== undefined) {
            yield* sql`DELETE FROM agent_task_dependencies WHERE task_id = ${input.id}`;
            for (const dependencyId of input.dependencies) {
              yield* sql`
                INSERT OR IGNORE INTO agent_task_dependencies (task_id, depends_on_task_id)
                VALUES (${input.id}, ${dependencyId})
              `;
            }
          }

          yield* recordUpdate(input.id, { kind: "note", message: "Task details updated.", actor });

          return yield* requireTask(input.id);
        }),
      );

      yield* notifyProject(task.projectId);
      return { task };
    }, dieUnlessRefused);

    const assign = Effect.fn("TaskService.assign")(function* (input: TaskAssignmentInput) {
      const row = yield* findRow(input.id);
      if (row === null) return yield* taskError("That task no longer exists.", input.id);
      const actor = input.actor ?? UserActor;

      yield* sql`UPDATE agent_tasks SET
        assigned_agent = ${input.assignedAgent},
        updated_at = ${yield* nowIso},
        updated_by_json = ${encodeJson(actor)}
      WHERE task_id = ${input.id}`;

      yield* recordUpdate(input.id, {
        kind: "assignment",
        message:
          input.assignedAgent === null ? "Task unassigned." : `Assigned to ${input.assignedAgent}.`,
        actor,
      });

      const task = yield* requireTask(input.id);
      yield* notifyProject(task.projectId);
      return { task };
    }, dieUnlessRefused);

    const addUpdate = Effect.fn("TaskService.addUpdate")(function* (input: TaskUpdateActionInput) {
      const row = yield* findRow(input.id);
      if (row === null) return yield* taskError("That task no longer exists.", input.id);
      const actor: TaskActor = input.actor ?? { type: "agent" };

      const task = yield* sql.withTransaction(
        Effect.gen(function* () {
          // Validate the status before anything is written, so a refused call
          // leaves no partial write. A blocker's message doubles as its reason
          // when none is stored yet.
          const change =
            input.status === undefined
              ? undefined
              : yield* statusChangeFor(row, input.id, input.status, actor, {
                  ...(input.status === "blocked"
                    ? { blockedReason: row.blocked_reason || input.message }
                    : {}),
                  ...(input.progress === undefined ? {} : { progress: input.progress }),
                });

          const artifacts =
            input.artifact === undefined
              ? undefined
              : [
                  ...fromJson(
                    decodeArtifactsJson,
                    row.artifacts_json,
                    [] as ReadonlyArray<TaskArtifact>,
                  ),
                  input.artifact,
                ];
          const progress = change?.progress ?? input.progress;

          // One UPDATE carries the flag, the artifact, the progress, and the
          // status columns together, so the whole call lands or none of it does.
          if (
            input.needsUser !== undefined ||
            artifacts !== undefined ||
            input.progress !== undefined ||
            change !== undefined
          ) {
            yield* sql`UPDATE agent_tasks SET
              needs_user = ${input.needsUser === undefined ? row.needs_user : input.needsUser ? 1 : 0},
              artifacts_json = ${artifacts === undefined ? row.artifacts_json : encodeJson(artifacts)},
              progress = ${progress ?? row.progress},
              ${
                change === undefined
                  ? sql``
                  : sql`
              status = ${change.status},
              blocked_reason = ${change.blockedReason},
              started_at = ${change.startedAt},
              completed_at = ${change.completedAt},
              confirmed_at = ${change.confirmedAt},`
              }
              updated_at = ${change?.timestamp ?? (yield* nowIso)},
              updated_by_json = ${encodeJson(actor)}
            WHERE task_id = ${input.id}`;
          }

          yield* recordUpdate(input.id, {
            kind: input.kind,
            message: input.message,
            actor,
            ...(change === undefined ? {} : { status: change.status }),
            ...(input.progress === undefined ? {} : { progress: input.progress }),
          });

          return yield* requireTask(input.id);
        }),
      );
      yield* notifyProject(task.projectId);
      return { task };
    }, dieUnlessRefused);

    const remove = Effect.fn("TaskService.delete")(function* (input: TaskDeleteInput) {
      const row = yield* findRow(input.id);
      if (row === null) return yield* taskError("That task no longer exists.", input.id);

      const removed = yield* sql.withTransaction(
        Effect.gen(function* () {
          let removed = 0;
          if (input.cascade === true) {
            const descendants = yield* sql<{ task_id: string }>`
              WITH RECURSIVE subtree(task_id) AS (
                SELECT task_id FROM agent_tasks WHERE task_id = ${input.id}
                UNION ALL
                SELECT t.task_id FROM agent_tasks t JOIN subtree s ON t.parent_task_id = s.task_id
              )
              SELECT task_id FROM subtree
            `;
            removed = descendants.length;
            for (const entry of descendants) {
              const id = TaskId.make(entry.task_id);
              yield* sql`DELETE FROM agent_task_dependencies WHERE task_id = ${id}`;
              yield* sql`DELETE FROM agent_task_updates WHERE task_id = ${id}`;
              yield* sql`DELETE FROM agent_tasks WHERE task_id = ${id}`;
            }
          } else {
            // Without a cascade the children are reparented, not orphaned.
            yield* sql`UPDATE agent_tasks SET parent_task_id = ${row.parent_task_id} WHERE parent_task_id = ${input.id}`;
            yield* sql`DELETE FROM agent_task_dependencies WHERE task_id = ${input.id}`;
            yield* sql`DELETE FROM agent_task_updates WHERE task_id = ${input.id}`;
            yield* sql`DELETE FROM agent_tasks WHERE task_id = ${input.id}`;
            removed = 1;
          }

          // Anything waiting on a removed task can no longer be blocked by it.
          yield* sql`DELETE FROM agent_task_dependencies WHERE depends_on_task_id = ${input.id}`;
          return removed;
        }),
      );

      yield* notifyProject(ProjectId.make(row.project_id));
      return { id: input.id, removed };
    }, dieUnlessRefused);

    return {
      list,
      subscribeList,
      detail,
      create,
      update,
      setStatus: setStatus,
      claim,
      confirm,
      assign,
      addUpdate,
      delete: remove,
    };
  }),
);
