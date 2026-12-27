import {
  TaskError,
  TaskFolderError,
  TeamWorkspaceError,
  type ProjectId,
  type TaskId,
} from "@ortres/contracts";
import * as Cause from "effect/Cause";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";
import * as RpcClientError from "effect/rpc/RpcClientError";

import * as TaskService from "../tasks/TaskService.ts";
import * as TeamWorkspaceService from "../team/TeamWorkspaceService.ts";
import * as TaskFolderStore from "../workspace/TaskFolderStore.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";

/**
 * Sends every task, team and task folder write to ortresd, their one writer (owned_tables.rs);
 * reads stay here.
 * A write runs here only when ortresd defers. An unanswered one fails: it may have been stored.
 */

/** Past ortresd's wait for a workflow check, the slowest part of a write. */
const WRITE_TIMEOUT = Duration.seconds(45);

const isUnanswered = Schema.is(RpcClientError.RpcClientError);

/**
 * `input` as ortresd can read it: without `undefined`, which would arrive as the `null` that
 * clears a field, and with half an emoji replaced as SQLite's UTF-8 replaces it.
 */
export function wireInput<A>(input: A): A {
  const convert = (value: unknown): unknown => {
    if (typeof value === "string") return value.toWellFormed();
    if (Array.isArray(value)) return value.map(convert);
    if (typeof value !== "object" || value === null) return value;
    return Object.fromEntries(
      Object.entries(value).flatMap(([key, item]) =>
        item === undefined ? [] : [[key, convert(item)]],
      ),
    );
  };
  return convert(input) as A;
}

/** Runs `write` in ortresd, or `here` when it defers. `unanswered` is the error without an answer. */
const forward = <A, E>(
  write: Effect.Effect<A, E | RpcClientError.RpcClientError>,
  here: Effect.Effect<A, E>,
  unanswered: (cause: unknown) => E,
): Effect.Effect<A, E> =>
  write.pipe(
    Effect.timeoutOrElse({
      duration: WRITE_TIMEOUT,
      orElse: () => Effect.fail(unanswered(new Error("ortresd did not answer in time"))),
    }),
    Effect.catchCause((cause): Effect.Effect<A, E> => {
      if (OrtresdInternal.isDeferral(cause)) return here;
      const error = Cause.findErrorOption(cause);
      if (Option.isSome(error) && isUnanswered(error.value)) {
        return Effect.fail(unanswered(error.value));
      }
      return Effect.failCause(cause as Cause.Cause<E>);
    }),
  );

const unansweredTask = (message: string, taskId: TaskId | undefined) => (cause: unknown) =>
  TaskError.make({ message, ...(taskId === undefined ? {} : { taskId }), cause });

/** Over the `TaskService` that reads and writes here. */
export const layerTaskServiceProxy = Layer.effect(
  TaskService.TaskService,
  Effect.gen(function* () {
    const here = yield* TaskService.TaskService;
    const ortresd = yield* OrtresdInternal.OrtresdInternal;

    const write = <Input extends { readonly id?: TaskId | undefined }, A>(
      name: string,
      there: (input: Input) => Effect.Effect<A, TaskError | RpcClientError.RpcClientError>,
      local: (input: Input) => Effect.Effect<A, TaskError>,
    ) =>
      Effect.fn(`TaskService.${name}`)(function* (input: Input) {
        return yield* forward(
          there(wireInput(input)),
          local(input),
          unansweredTask(
            "The task change could not be confirmed. Read the task before trying again.",
            input.id,
          ),
        );
      });

    const subscribeList: TaskService.TaskService["Service"]["subscribeList"] = (input) =>
      ortresd["internal.tasks.streamChanges"]({ projectId: input.projectId }).pipe(
        Stream.mapEffect(() => here.list(input)),
        Stream.catchCause((cause) => {
          if (OrtresdInternal.isDeferral(cause)) return here.subscribeList(input);
          const error = Cause.findErrorOption(cause);
          return Option.isSome(error) && isUnanswered(error.value)
            ? Stream.fail(unansweredTask("The task list stopped updating.", undefined)(error.value))
            : Stream.failCause(cause as Cause.Cause<TaskError>);
        }),
      );

    return TaskService.TaskService.of({
      list: here.list,
      detail: here.detail,
      subscribeList,
      create: write("create", (input) => ortresd["internal.tasks.create"](input), here.create),
      update: write("update", (input) => ortresd["internal.tasks.update"](input), here.update),
      setStatus: write(
        "setStatus",
        (input) => ortresd["internal.tasks.setStatus"](input),
        here.setStatus,
      ),
      claim: write("claim", (input) => ortresd["internal.tasks.claim"](input), here.claim),
      confirm: write("confirm", (input) => ortresd["internal.tasks.confirm"](input), here.confirm),
      assign: write("assign", (input) => ortresd["internal.tasks.assign"](input), here.assign),
      addUpdate: write(
        "addUpdate",
        (input) => ortresd["internal.tasks.addUpdate"](input),
        here.addUpdate,
      ),
      delete: write("delete", (input) => ortresd["internal.tasks.delete"](input), here.delete),
    });
  }),
);

/** Over the `TeamWorkspaceService` that reads and writes here. */
export const layerTeamWorkspaceServiceProxy = Layer.effect(
  TeamWorkspaceService.TeamWorkspaceService,
  Effect.gen(function* () {
    const here = yield* TeamWorkspaceService.TeamWorkspaceService;
    const ortresd = yield* OrtresdInternal.OrtresdInternal;

    const failure = (message: string, projectId: ProjectId) => (cause: unknown) =>
      TeamWorkspaceError.make({ message, projectId, cause });

    return TeamWorkspaceService.TeamWorkspaceService.of({
      get: here.get,
      save: Effect.fn("TeamWorkspaceService.save")(function* (input, options) {
        return yield* forward(
          // The check itself cannot cross; ortresd asks for it back (OrtresdWorkflowCheck.ts).
          ortresd["internal.teamWorkspace.save"]({
            ...wireInput(input),
            checkWorkflow: options?.refuseWorkflowEdit !== undefined,
          }),
          here.save(input, options),
          failure("The team workspace could not be saved.", input.projectId),
        );
      }),
      claimRequest: Effect.fn("TeamWorkspaceService.claimRequest")(function* (input) {
        return yield* forward(
          ortresd["internal.teamWorkspace.claimRequest"](wireInput(input)),
          here.claimRequest(input),
          failure("The team request could not be claimed.", input.projectId),
        );
      }),
      releaseRequest: Effect.fn("TeamWorkspaceService.releaseRequest")(function* (input) {
        return yield* forward(
          ortresd["internal.teamWorkspace.releaseRequest"](wireInput(input)),
          here.releaseRequest(input),
          failure("The team request could not be released.", input.projectId),
        );
      }),
      moveTeam: Effect.fn("TeamWorkspaceService.moveTeam")(function* (input) {
        return yield* forward(
          ortresd["internal.teamWorkspace.moveTeam"](wireInput(input)),
          here.moveTeam(input),
          failure("The team could not be moved.", input.fromProjectId),
        );
      }),
    });
  }),
);

const unansweredTaskFolder = (cause: unknown) =>
  new TaskFolderError({ operation: "read", detail: "Could not read task folders.", cause });

/** Over the `TaskFolderStore` that reads and writes here. */
export const layerTaskFolderStoreProxy = Layer.effect(
  TaskFolderStore.TaskFolderStore,
  Effect.gen(function* () {
    const here = yield* TaskFolderStore.TaskFolderStore;
    const ortresd = yield* OrtresdInternal.OrtresdInternal;

    return TaskFolderStore.TaskFolderStore.of({
      findContaining: here.findContaining,
      list: here.list,
      put: Effect.fn("TaskFolderStore.put")(function* (taskFolder) {
        yield* forward(
          ortresd["internal.taskFolders.put"](wireInput(taskFolder)),
          here.put(taskFolder),
          unansweredTaskFolder,
        );
      }),
      remove: Effect.fn("TaskFolderStore.remove")(function* (root) {
        yield* forward(
          ortresd["internal.taskFolders.remove"](wireInput({ root })),
          here.remove(root),
          unansweredTaskFolder,
        );
      }),
    });
  }),
);

/** `TaskService`, writing through ortresd when it started this server. */
export const layerTaskService = Layer.unwrap(
  Effect.map(
    OrtresdInternal.OrtresdInternalConfig,
    Option.match({
      onNone: () => TaskService.layer,
      onSome: () =>
        layerTaskServiceProxy.pipe(
          Layer.provide(TaskService.layer),
          Layer.provide(OrtresdInternal.layerFromConfig),
        ),
    }),
  ),
);

/** `TeamWorkspaceService`, writing through ortresd when it started this server. */
export const layerTeamWorkspaceService = Layer.unwrap(
  Effect.map(
    OrtresdInternal.OrtresdInternalConfig,
    Option.match({
      onNone: () => TeamWorkspaceService.layer,
      onSome: () =>
        layerTeamWorkspaceServiceProxy.pipe(
          Layer.provide(TeamWorkspaceService.layer),
          Layer.provide(OrtresdInternal.layerFromConfig),
        ),
    }),
  ),
);

/** `TaskFolderStore`, writing through ortresd when it started this server. */
export const layerTaskFolderStore = Layer.unwrap(
  Effect.map(
    OrtresdInternal.OrtresdInternalConfig,
    Option.match({
      onNone: () => TaskFolderStore.layer,
      onSome: () =>
        layerTaskFolderStoreProxy.pipe(
          Layer.provide(TaskFolderStore.layer),
          Layer.provide(OrtresdInternal.layerFromConfig),
        ),
    }),
  ),
);
