import {
  CommandId,
  GuestShareId,
  ProjectId,
  ProjectIconOverride,
  ThreadId,
} from "@ortres/contracts";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Schema from "effect/Schema";

import * as CloudManagedEndpointRuntime from "../cloud/ManagedEndpointRuntime.ts";
import * as Orchestrator from "../orchestration-v2/Orchestrator.ts";
import * as ThreadManagementService from "../orchestration-v2/ThreadManagementService.ts";
import * as ProjectService from "../project/ProjectService.ts";
import * as ScheduledTaskService from "../scheduledTasks/ScheduledTaskService.ts";

const Project = {
  commandId: CommandId,
  projectId: ProjectId,
  title: Schema.String,
  workspaceRoot: Schema.String,
};

const Request = Schema.Union([
  Schema.Struct({ op: Schema.Literal("ready") }),
  Schema.Struct({ op: Schema.Literal("projectCreate"), input: Schema.Struct(Project) }),
  Schema.Struct({ op: Schema.Literal("projectBootstrap"), input: Schema.Struct(Project) }),
  Schema.Struct({
    op: Schema.Literal("projectUpdate"),
    input: Schema.Struct({
      commandId: CommandId,
      projectId: ProjectId,
      projectIcon: Schema.optionalKey(ProjectIconOverride),
    }),
  }),
  Schema.Struct({
    op: Schema.Literal("adoptFolder"),
    input: Schema.Struct({ commandId: CommandId, threadId: ThreadId, projectId: ProjectId }),
  }),
  Schema.Struct({
    op: Schema.Literal("moveThreadTasks"),
    input: Schema.Struct({ threadIds: Schema.Array(ThreadId), projectId: ProjectId }),
  }),
  Schema.Struct({ op: Schema.Literal("connectHostname") }),
  Schema.Struct({
    op: Schema.Literal("guestShareOpen"),
    input: Schema.Struct({
      commandId: CommandId,
      threadId: ThreadId,
      shareId: GuestShareId,
      host: Schema.String,
      expiresAt: Schema.String,
    }),
  }),
]);
type Request = typeof Request.Type;
const decodeRequest = Schema.decodeUnknownEffect(Request);
const encodeDefect = Schema.encodeUnknownEffect(Schema.Defect());
const isConflict = Schema.is(ProjectService.ProjectConflictError);

/** `error` is the refusal as `Schema.Defect` sends it, so ortresd can nest it in its own error. */
export type DispatchAnswer =
  | { readonly ok: unknown }
  | {
      readonly error: {
        readonly message: string;
        readonly defect: unknown;
        readonly conflictingProjectId?: ProjectId;
      };
    };

export type Dispatcher = (request: Request) => Effect.Effect<DispatchAnswer>;

/**
 * The commands ortresd has Node dispatch. `layerVcs`, where ortresd's requests are served, is
 * built below the runtime: it provides this registry empty and `layerRegister` fills it. Until
 * then a request dies, so ortresd hands its method back before it writes anything.
 */
export class OrtresdDispatch extends Context.Service<
  OrtresdDispatch,
  {
    readonly register: (dispatcher: Dispatcher) => Effect.Effect<void>;
    /** Dies while nothing is registered. */
    readonly dispatch: Dispatcher;
  }
>()("ortres/ortresd/OrtresdDispatch") {}

export const layer = Layer.sync(OrtresdDispatch, () => {
  let registered: Dispatcher | null = null;
  return {
    register: Effect.fn("OrtresdDispatch.register")(function* (dispatcher: Dispatcher) {
      yield* Effect.sync(() => {
        registered = dispatcher;
      });
    }),
    dispatch: Effect.fn("OrtresdDispatch.dispatch")(function* (request: Request) {
      if (registered === null) return yield* Effect.die("No dispatcher is registered yet");
      return yield* registered(request);
    }),
  };
});

export const make = Effect.gen(function* () {
  const projects = yield* ProjectService.ProjectService;
  const threads = yield* ThreadManagementService.ThreadManagementService;
  const tasks = yield* ScheduledTaskService.ScheduledTaskService;
  const orchestrator = yield* Orchestrator.OrchestratorV2;
  const endpoint = yield* CloudManagedEndpointRuntime.CloudManagedEndpointRuntime;
  const answer = <E extends { readonly message: string }>(run: Effect.Effect<unknown, E>) =>
    run.pipe(
      Effect.map((value): DispatchAnswer => ({ ok: value })),
      Effect.catch((error) =>
        encodeDefect(error).pipe(
          Effect.orDie,
          Effect.map((defect): DispatchAnswer => ({
            error: {
              message: error.message,
              defect,
              ...(isConflict(error) ? { conflictingProjectId: error.conflictingProjectId } : {}),
            },
          })),
        ),
      ),
    );
  const dispatcher: Dispatcher = (request) => {
    switch (request.op) {
      case "ready":
        return Effect.succeed({ ok: null });
      case "projectCreate":
        return answer(
          projects.create(request.input).pipe(Effect.map((project) => ({ projectId: project.id }))),
        );
      case "projectBootstrap":
        return answer(
          projects
            .bootstrap(request.input)
            .pipe(Effect.map(({ project, created }) => ({ projectId: project.id, created }))),
        );
      case "projectUpdate":
        return answer(projects.update(request.input).pipe(Effect.as(null)));
      case "adoptFolder":
        return answer(
          threads
            .dispatch({ type: "thread.project.adopt-folder", ...request.input })
            .pipe(Effect.map(({ sequence }) => ({ sequence }))),
        );
      case "moveThreadTasks":
        return answer(tasks.moveThreadTasks(request.input).pipe(Effect.as(null)));
      case "connectHostname":
        return endpoint.inspectConnector.pipe(
          Effect.map((facts): DispatchAnswer => ({ ok: facts?.hostname ?? null })),
        );
      // `GuestShareService.create` dispatches on the orchestrator itself.
      case "guestShareOpen":
        return answer(
          orchestrator
            .dispatch({ type: "thread.guest-share.open", ...request.input })
            .pipe(Effect.map(({ sequence }) => ({ sequence }))),
        );
    }
  };
  return dispatcher;
});

export const layerRegister = Layer.effectDiscard(
  Effect.gen(function* () {
    const registry = yield* OrtresdDispatch;
    yield* registry.register(yield* make);
  }),
);

export const makeHandlers = Effect.gen(function* () {
  const registry = yield* OrtresdDispatch;
  return {
    orchestrationDispatch: (payload: unknown) =>
      decodeRequest(payload).pipe(Effect.orDie, Effect.flatMap(registry.dispatch)),
  };
});
