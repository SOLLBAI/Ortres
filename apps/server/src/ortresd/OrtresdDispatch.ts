import {
  CommandId,
  GitRunStackedActionResult,
  GuestShareId,
  MessageId,
  ModelSelection,
  OrchestrationV2Actor,
  OrchestrationV2CreationSource,
  OrchestrationV2LinkRequestRecord,
  ProjectId,
  ProjectIconOverride,
  ProviderInteractionMode,
  RuntimeMode,
  ScheduledTask,
  ScheduledTaskId,
  ThreadId,
} from "@ortres/contracts";
import * as Cause from "effect/Cause";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Schema from "effect/Schema";

import * as CloudManagedEndpointRuntime from "../cloud/ManagedEndpointRuntime.ts";
import { linkCreatedPullRequest } from "../git/linkCreatedPullRequest.ts";
import { refreshPushedPullRequests } from "../git/refreshPushedPullRequests.ts";
import * as Orchestrator from "../orchestration-v2/Orchestrator.ts";
import * as ProjectStore from "../orchestration-v2/ProjectStore.ts";
import * as ThreadLaunchService from "../orchestration-v2/ThreadLaunchService.ts";
import * as ThreadManagementService from "../orchestration-v2/ThreadManagementService.ts";
import * as ProjectSetupScriptRunner from "../project/ProjectSetupScriptRunner.ts";
import * as ProjectService from "../project/ProjectService.ts";
import * as RepositoryIdentityResolver from "../project/RepositoryIdentityResolver.ts";
import * as PullRequestService from "../pullRequest/PullRequestService.ts";
import * as ScheduledTaskService from "../scheduledTasks/ScheduledTaskService.ts";
import * as SecureRandom from "effect/crypto/SecureRandom";

const Project = {
  commandId: CommandId,
  projectId: ProjectId,
  title: Schema.String,
  workspaceRoot: Schema.String,
};

/** What a due scheduled task launches: the fields `runTask` sets. */
export const ScheduledLaunch = Schema.Struct({
  commandId: CommandId,
  projectId: ProjectId,
  title: Schema.String,
  modelSelection: ModelSelection,
  runtimeMode: RuntimeMode,
  interactionMode: ProviderInteractionMode,
  workspaceStrategy: ScheduledTask.fields.workspaceStrategy,
  initialMessage: Schema.Struct({
    messageId: MessageId,
    scheduledTaskId: ScheduledTaskId,
    text: Schema.String,
  }),
  createdBy: OrchestrationV2Actor,
  creationSource: OrchestrationV2CreationSource,
});
/** What it sends to the thread it is bound to. */
export const ScheduledSend = Schema.Struct({
  projectId: ProjectId,
  commandId: CommandId,
  threadId: ThreadId,
  messageId: MessageId,
  scheduledTaskId: ScheduledTaskId,
  text: Schema.String,
  freshContext: Schema.optionalKey(Schema.Boolean),
  createdBy: OrchestrationV2Actor,
  creationSource: OrchestrationV2CreationSource,
});

const Request = Schema.Union([
  Schema.Struct({ op: Schema.Literal("scheduledTaskLaunch"), input: ScheduledLaunch }),
  Schema.Struct({ op: Schema.Literal("scheduledTaskSend"), input: ScheduledSend }),
  Schema.Struct({ op: Schema.Literal("ready") }),
  Schema.Struct({
    op: Schema.Literal("projectSetupScript"),
    input: Schema.Struct({
      threadId: ThreadId,
      projectCwd: Schema.String,
      worktreePath: Schema.String,
    }),
  }),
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
    op: Schema.Literal("linkRequestRecord"),
    input: OrchestrationV2LinkRequestRecord,
  }),
  Schema.Struct({
    op: Schema.Literal("stackedActionFinished"),
    input: Schema.Struct({
      cwd: Schema.String,
      threadId: Schema.optionalKey(ThreadId),
      projectId: Schema.optionalKey(ProjectId),
      result: GitRunStackedActionResult,
    }),
  }),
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
  const launches = yield* ThreadLaunchService.ThreadLaunchService;
  const tasks = yield* ScheduledTaskService.ScheduledTaskService;
  const setupScripts = yield* ProjectSetupScriptRunner.ProjectSetupScriptRunner;
  const orchestrator = yield* Orchestrator.OrchestratorV2;
  const random = yield* SecureRandom.SecureRandom;
  const stackedActionServices = yield* Effect.context<
    | Orchestrator.OrchestratorV2
    | ProjectService.ProjectService
    | ProjectStore.ProjectStoreV2
    | PullRequestService.PullRequestService
    | RepositoryIdentityResolver.RepositoryIdentityResolver
  >();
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
      // A pull request's new or moved worktree; ortresd logs a failure and goes on.
      case "projectSetupScript":
        return answer(setupScripts.runForThread(request.input).pipe(Effect.as(null)));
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
      // A refusal is the task's `lastRunError`, so it is worded as the scheduler words it.
      case "scheduledTaskLaunch":
        return launches
          .launch({
            ...request.input,
            initialMessage: { ...request.input.initialMessage, attachments: [] },
          })
          .pipe(
            Effect.map((launched): DispatchAnswer => ({ ok: { threadId: launched.threadId } })),
            Effect.catchCause((cause) =>
              Effect.succeed({ ok: { error: ScheduledTaskService.dispatchErrorMessage(cause) } }),
            ),
          );
      case "scheduledTaskSend":
        return threads.sendToThread({ ...request.input, attachments: [], mode: "queue" }).pipe(
          Effect.as<DispatchAnswer>({ ok: {} }),
          Effect.catchCause((cause) =>
            Effect.succeed({
              ok: {
                error: ScheduledTaskService.dispatchErrorMessage(cause),
                notFound:
                  (Cause.squash(cause) as { readonly _tag?: unknown } | null)?._tag ===
                  "ThreadManagementThreadNotFoundError",
              },
            }),
          ),
        );
      case "moveThreadTasks":
        return answer(tasks.moveThreadTasks(request.input).pipe(Effect.as(null)));
      case "connectHostname":
        return endpoint.inspectConnector.pipe(
          Effect.map((facts): DispatchAnswer => ({ ok: facts?.hostname ?? null })),
        );
      case "linkRequestRecord":
        return answer(
          threads.dispatch(request.input).pipe(Effect.map(({ sequence }) => ({ sequence }))),
        );
      // What ws.ts does once an action succeeded. Neither fails.
      case "stackedActionFinished": {
        const { result, threadId, ...input } = request.input;
        return (
          threadId === undefined
            ? Effect.void
            : linkCreatedPullRequest({
                threadId,
                cwd: input.cwd,
                result,
                commandId: random
                  .uuidV4()
                  .pipe(Effect.map((id) => CommandId.make(`server:pr-created-link:${id}`))),
              })
        ).pipe(
          Effect.andThen(refreshPushedPullRequests({ ...input, threadId }, result)),
          Effect.provideContext(stackedActionServices),
          Effect.as<DispatchAnswer>({ ok: null }),
        );
      }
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
