import {
  type ApplicationStoredEvent,
  OrchestrationV2CommandOutputError,
  OrchestrationV2ForceStopThreadError,
  OrchestrationV2ForceStopThreadResult,
  OrchestrationV2StopWorkflowError,
  OrchestrationV2StoredEvent,
  Project,
  type ProjectId,
  ProviderInteractionMode,
  RuntimeMode,
  TaskFolderError,
  ThreadId,
} from "@ortres/contracts";
import * as ProviderEventLoggers from "@ortres/provider-core/server/ProviderEventLoggers";
import * as HostProcess from "@ortres/shared/HostProcess";
import { resolveSelfInvocation } from "@ortres/shared/nodeRuntime";
import * as Cause from "effect/Cause";
import * as Context from "effect/Context";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as Ref from "effect/Ref";
import * as Schedule from "effect/Schedule";
import * as Schema from "effect/Schema";
import * as Scope from "effect/Scope";
import * as Semaphore from "effect/Semaphore";
import * as Stream from "effect/Stream";
import * as SqlClient from "effect/sql/SqlClient";

import * as ServerConfig from "../config.ts";
import * as CommandOutputHub from "../orchestration-v2/CommandOutputHub.ts";
import { DispatchModeLimit } from "../orchestration-v2/DispatchModeLimit.ts";
import * as EventSink from "../orchestration-v2/EventSink.ts";
import * as LegacyV1ThreadImporter from "../orchestration-v2/legacy/LegacyV1ThreadImporter.ts";
import * as Orchestrator from "../orchestration-v2/Orchestrator.ts";
import * as ProjectStore from "../orchestration-v2/ProjectStore.ts";
import * as ProviderRuntimeRecoveryService from "../orchestration-v2/ProviderRuntimeRecoveryService.ts";
import * as ProviderSessionManager from "../orchestration-v2/ProviderSessionManager.ts";
import * as PullRequestSyncReactor from "../orchestration-v2/PullRequestSyncReactor.ts";
import * as ThreadCommandExecutor from "../orchestration-v2/ThreadCommandExecutor.ts";
import * as ThreadLaunchService from "../orchestration-v2/ThreadLaunchService.ts";
import * as ThreadManagementService from "../orchestration-v2/ThreadManagementService.ts";
import * as OrchestrationEventStore from "../persistence/OrchestrationEventStore.ts";
import * as ProjectEnrichmentService from "../project/ProjectEnrichmentService.ts";
import * as ProjectService from "../project/ProjectService.ts";
import * as WorktreeSetupTracker from "../project/WorktreeSetupTracker.ts";
import { readLegacySubagentThreadIds } from "../provider/legacySubagentThreadIds.ts";
import * as ProviderInstanceRegistry from "../provider/ProviderInstanceRegistry.ts";
import * as ProviderRegistry from "../provider/ProviderRegistry.ts";
import { forkParked } from "../serverActivation.ts";
import { wireJson } from "./OrtresdAcpSessions.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";
import * as OrtresdProviderInstances from "./OrtresdProviderInstances.ts";

/**
 * The orchestration services of a server whose threads ortresd runs. They read the shared database
 * as before and leave each write and each live session to ortresd (node_threads.rs). What only a
 * thread's own process may do dies here, so that a caller nobody thought of cannot write as well.
 */

type Method =
  | "write"
  | "projects.mutate"
  | "projects.syncFolders"
  | "dispatch"
  | "autoArmLimitRecovery"
  | "cancelDelegatedTask"
  | "recoverDelegatedTask"
  | "delegatedTaskResultPending"
  | "restartContinuationPending"
  | "awaitRestartContinuation"
  | "forceStopThread"
  | "stopWorkflow"
  | "ensureTranscript"
  | "reactors.start"
  | "reactors.syncPullRequest"
  | "launch"
  | "checkWorktreeBase"
  | "isNonGitProject"
  | "retryPreparation"
  | "prepareRun"
  | "cancelSetup"
  | "sessions.isLive"
  | "sessions.close"
  | "sessions.closeInstance"
  | "sessions.release"
  | "sessions.stillClosing";

/** ortresd's error as it sent it, or why there is no answer. */
class NoAnswerError extends Schema.TaggedError<NoAnswerError, { readonly brand: unique symbol }>()(
  "NoAnswerError",
  { answered: Schema.Unknown },
) {
  override get message(): string {
    return "ortresd did not do what this server asked of the threads it runs.";
  }
}

/** Beside ortresd's error, when a thread's modes are above the caller's DispatchModeLimit. */
const decodeModeRefusal = Schema.decodeUnknownOption(
  Schema.Struct({
    dispatchModeRefusal: Schema.Struct({
      threadId: ThreadId,
      mode: Schema.Literals(["runtime", "interaction"]),
      runtimeMode: RuntimeMode,
      interactionMode: ProviderInteractionMode,
    }),
  }),
);

type Ortresd = OrtresdInternal.OrtresdThreadCalls["Service"];

type BeforePublish = (events: ReadonlyArray<ApplicationStoredEvent>) => Effect.Effect<void>;

class OrtresdThreads extends Context.Service<
  OrtresdThreads,
  {
    /** Lets ortresd write and run agents. Every call waits for it. */
    readonly begin: (
      input: Parameters<Ortresd["internal.orchestration.begin"]>[0],
    ) => Effect.Effect<void>;
    readonly call: (method: Method, input: unknown) => Effect.Effect<unknown, NoAnswerError>;
    readonly started: Effect.Effect<Ortresd>;
    readonly stop: Effect.Effect<void>;
    /** Readers here know every event up to `sequence` once it returns. */
    readonly publishThrough: (sequence: number) => Effect.Effect<void>;
    /** Runs with what ortresd committed, before the readers here are told. */
    readonly beforePublish: (run: BeforePublish) => Effect.Effect<void>;
  }
>()("ortres/ortresd/OrtresdThreads") {}

const FOLLOW_RETRY = "1 second";
const PUBLISH_RETRIES = 5;
const dies = (what: string) => () =>
  Effect.die(`${what} was called in this server, but ortresd runs the threads`);

const makeLink = Effect.gen(function* () {
  const client = yield* OrtresdInternal.OrtresdThreadCalls;
  const events = yield* OrchestrationEventStore.OrchestrationEventStore;
  const sink = yield* EventSink.EventSinkV2;
  const begun = yield* Deferred.make<void>();
  const publishing = yield* Semaphore.make(1);
  // Before ortresd begins, so that none of its commits is missed.
  let published = yield* events.latestApplicationSequence.pipe(Effect.orDie);

  let beforePublish: BeforePublish = () => Effect.void;

  const publishThrough = Effect.fn("OrtresdThreads.publishThrough")(function* (sequence: number) {
    yield* Effect.gen(function* () {
      if (sequence <= published) return;
      const stored = yield* events
        .readApplicationEvents({
          afterSequence: published,
          throughSequence: sequence,
          skipUnknownEventTypes: true,
        })
        .pipe(
          Stream.runCollect,
          Effect.retry({ times: PUBLISH_RETRIES, schedule: Schedule.spaced("200 millis") }),
        );
      yield* beforePublish(stored);
      yield* sink.publishStored(stored);
      published = sequence;
    }).pipe(
      Effect.uninterruptible,
      publishing.withPermits(1),
      // ortresd committed them. The next commit publishes what is missing here.
      Effect.catchCause((cause) =>
        Effect.logError("Could not read the events that ortresd committed", { cause }),
      ),
    );
  });

  yield* Deferred.await(begun).pipe(
    Effect.andThen(
      Stream.runForEach(client["internal.orchestration.committed"](), publishThrough).pipe(
        Effect.catchCause((cause) =>
          Effect.logWarning("Lost sight of what ortresd commits", { cause }),
        ),
        Effect.andThen(Effect.sleep(FOLLOW_RETRY)),
        Effect.forever,
      ),
    ),
    Effect.forkScoped,
  );

  const started = Deferred.await(begun).pipe(Effect.as(client));
  return OrtresdThreads.of({
    begin: Effect.fn("OrtresdThreads.begin")((input) =>
      client["internal.orchestration.begin"](input).pipe(
        Effect.asVoid,
        Effect.orDie,
        Effect.onExit((exit) => Deferred.done(begun, exit)),
      ),
    ),
    call: Effect.fn("OrtresdThreads.call")(function* (method, input) {
      const ortresd = yield* started;
      const limit = yield* DispatchModeLimit;
      const payload = {
        method,
        input: wireJson(input),
        ...(limit === undefined
          ? {}
          : {
              limit: { runtimeMode: limit.runtimeMode, interactionMode: limit.interactionMode },
            }),
      };
      return yield* ortresd["internal.orchestration.call"](payload).pipe(
        Effect.catchCause((cause) =>
          Effect.gen(function* () {
            if (Cause.hasInterruptsOnly(cause)) return yield* Effect.interrupt;
            const answered = Cause.squash(cause);
            const refusal = decodeModeRefusal(answered);
            if (limit?.refused !== undefined && Option.isSome(refusal)) {
              yield* Ref.set(limit.refused, refusal.value.dispatchModeRefusal);
            }
            return yield* new NoAnswerError({ answered });
          }),
        ),
      );
    }),
    started,
    // Before it began ortresd runs nothing.
    stop: Effect.flatMap(Deferred.isDone(begun), (isBegun) =>
      isBegun ? Effect.asVoid(client["internal.orchestration.stop"]()) : Effect.void,
    ).pipe(
      Effect.catchCause((cause) => Effect.logWarning("ortresd did not stop its agents", { cause })),
    ),
    publishThrough,
    beforePublish: Effect.fn("OrtresdThreads.beforePublish")((run) =>
      Effect.sync(() => {
        beforePublish = run;
      }),
    ),
  });
});

const layerLink = Layer.effect(OrtresdThreads, makeLink).pipe(
  Layer.provide(OrtresdInternal.layerFromConfig),
);

/** The error ortresd answered with, or `lost` around what else went wrong. */
const failure = <E>(error: Schema.Codec<E, unknown>, lost: (cause: unknown) => E) => {
  const decode = Schema.decodeUnknownEffect(Schema.toCodecJson(error));
  return ({ answered }: NoAnswerError): Effect.Effect<never, E> =>
    decode(answered).pipe(
      Effect.orElseSucceed(() => lost(answered)),
      Effect.flatMap(Effect.fail),
    );
};

const answer = <A>(schema: Schema.Codec<A, unknown>) => {
  const decode = Schema.decodeUnknownEffect(Schema.toCodecJson(schema));
  return <E, R>(called: Effect.Effect<unknown, E, R>): Effect.Effect<A, E, R> =>
    Effect.flatMap(called, (value) => decode(value).pipe(Effect.orDie));
};

const StoredEvents = Schema.Array(OrchestrationV2StoredEvent);
const MutatedProject = Schema.Struct({ project: Project, publishThrough: Schema.Int });
const Dispatched = Schema.Struct({
  sequence: Schema.Int,
  storedEvents: StoredEvents,
  replayed: Schema.Boolean,
});
/** A dispatch in ortresd, once readers here know its events. */
const dispatched =
  (threads: OrtresdThreads["Service"]) =>
  <E, R>(called: Effect.Effect<unknown, E, R>) =>
    called.pipe(
      answer(Dispatched),
      Effect.tap(({ sequence }) => threads.publishThrough(sequence)),
      Effect.map(({ replayed, ...result }) =>
        replayed ? { ...result, replayed: true as const } : result,
      ),
    );
const ImportSummary = Schema.Struct({
  importedThreadCount: Schema.Int,
  importedMessageCount: Schema.Int,
});

/** `EventSinkV2` over the sink of this server, which then only reads and publishes. */
export const layerEventSink = Layer.effect(
  EventSink.EventSinkV2,
  Effect.gen(function* () {
    const local = yield* EventSink.EventSinkV2;
    const threads = yield* OrtresdThreads;
    const failed = (eventCount: number) =>
      failure(
        EventSink.EventSinkWriteError,
        (cause) => new EventSink.EventSinkWriteError({ eventCount, cause }),
      );
    const publish = (stored: ReadonlyArray<OrchestrationV2StoredEvent>) =>
      threads.publishThrough(stored.at(-1)?.sequence ?? 0);
    return EventSink.EventSinkV2.of({
      ...local,
      write: Effect.fn("OrtresdThreads.write")((input) =>
        input.events.length === 0
          ? Effect.succeed([])
          : threads
              .call("write", input)
              .pipe(
                Effect.catch(failed(input.events.length)),
                answer(StoredEvents),
                Effect.tap(publish),
              ),
      ),
      commitCommand: dies("EventSink.commitCommand"),
      commitProjectCommand: dies("EventSink.commitProjectCommand"),
      commitRejectedProjectCommand: dies("EventSink.commitRejectedProjectCommand"),
      consumeProviderEvents: dies("EventSink.consumeProviderEvents"),
      withProviderBatch: dies("EventSink.withProviderBatch"),
      writeWithEffects: dies("EventSink.writeWithEffects"),
      writeIfRunCurrent: dies("EventSink.writeIfRunCurrent"),
      writeIfProviderThreadOwner: dies("EventSink.writeIfProviderThreadOwner"),
      writeIfProviderThreadUnchanged: dies("EventSink.writeIfProviderThreadUnchanged"),
      writeIfTurnItemUnchanged: dies("EventSink.writeIfTurnItemUnchanged"),
      writeIfSubagentUnchanged: dies("EventSink.writeIfSubagentUnchanged"),
      commitRejectedCommand: dies("EventSink.commitRejectedCommand"),
    });
  }),
).pipe(Layer.provide(layerLink));

const ProjectRefusal = Schema.Union([
  ProjectService.ProjectNotFoundError,
  ProjectService.ProjectConflictError,
  ProjectService.ProjectNotEmptyError,
  ProjectService.ProjectInvalidError,
  ProjectService.ProjectOperationError,
]);

/**
 * The projects as this server reads them. ortresd makes every change, also those of its own
 * clients: only one process can keep a folder to one project.
 */
export const layerProjectService = Layer.effect(
  ProjectService.ProjectService,
  Effect.gen(function* () {
    const threads = yield* OrtresdThreads;
    const projects = yield* ProjectStore.ProjectStoreV2;
    const enrichment = yield* ProjectEnrichmentService.ProjectEnrichmentService;
    const refused = (projectId: ProjectId) =>
      failure(
        ProjectRefusal,
        (cause) =>
          new ProjectService.ProjectOperationError({
            operation: "dispatch-project-command",
            projectId,
            cause,
          }),
      );
    const mutate = Effect.fn("OrtresdThreads.mutateProject")(function* (
      type: "project.create" | "project.update" | "project.delete",
      input: { readonly projectId: ProjectId },
    ) {
      const { project, publishThrough } = yield* threads
        .call("projects.mutate", { ...input, type })
        .pipe(Effect.catch(refused(input.projectId)), answer(MutatedProject));
      yield* threads.publishThrough(publishThrough);
      return project;
    });
    yield* threads.beforePublish(
      Effect.fn("OrtresdThreads.forgetProjectMetadata")(
        function* (events) {
          for (const event of events) {
            if ("event" in event) continue;
            if (
              event.type === "project.meta-updated" &&
              event.payload.workspaceRoot === undefined &&
              event.payload.faviconPath === undefined
            )
              continue;
            const project = yield* projects.get(event.aggregateId, { includeDeleted: true });
            if (Option.isSome(project)) yield* enrichment.invalidate([project.value.workspaceRoot]);
          }
        },
        Effect.catchCause((cause) =>
          Effect.logWarning("Could not forget the metadata of a changed project", { cause }),
        ),
      ),
    );
    return yield* ProjectService.makeWith({
      create: (input) => mutate("project.create", input),
      update: (input) => mutate("project.update", input),
      delete: (input) => mutate("project.delete", input),
      syncFolders: Effect.fn("OrtresdThreads.syncFolders")((projectId) =>
        threads
          .call("projects.syncFolders", projectId)
          .pipe(Effect.catch(refused(projectId)), Effect.asVoid),
      ),
    });
  }),
).pipe(Layer.provide([layerLink, ThreadCommandExecutor.layer]));

/** `OrchestratorV2` over the orchestrator of this server, which then only reads. */
export const layerOrchestrator = Layer.effect(
  Orchestrator.OrchestratorV2,
  Effect.gen(function* () {
    const local = yield* Orchestrator.OrchestratorV2;
    const threads = yield* OrtresdThreads;
    type DispatchError = Orchestrator.OrchestratorDispatchError;
    const refused = (commandId: DispatchError["commandId"], commandType: string) =>
      failure(
        Orchestrator.OrchestratorV2Error,
        (cause) => new Orchestrator.OrchestratorDispatchError({ commandId, commandType, cause }),
      );
    const unread = (threadId: Orchestrator.OrchestratorProjectionError["threadId"]) =>
      failure(
        Orchestrator.OrchestratorProjectionError,
        (cause) => new Orchestrator.OrchestratorProjectionError({ threadId, cause }),
      );
    const dispatch: Orchestrator.OrchestratorV2Shape["dispatch"] = (command) =>
      threads
        .call("dispatch", command)
        .pipe(Effect.catch(refused(command.commandId, command.type)), dispatched(threads));
    return Orchestrator.OrchestratorV2.of({
      ...local,
      dispatch,
      autoArmLimitRecovery: Effect.fn("OrtresdThreads.autoArmLimitRecovery")((input) =>
        threads
          .call("autoArmLimitRecovery", input)
          .pipe(Effect.catch(refused(input.commandId, "autoArmLimitRecovery")), Effect.asVoid),
      ),
      cancelDelegatedTask: Effect.fn("OrtresdThreads.cancelDelegatedTask")(
        ({ command, parentThreadId, stopDescendants, taskId }) =>
          stopDescendants(dispatch).pipe(
            Effect.andThen(
              threads
                .call("cancelDelegatedTask", { parentThreadId, taskId, command })
                .pipe(Effect.catch(refused(command.commandId, command.type))),
            ),
            Effect.asVoid,
          ),
      ),
      recoverDelegatedTask: Effect.fn("OrtresdThreads.recoverDelegatedTask")((threadId, options) =>
        threads
          .call("recoverDelegatedTask", { threadId, ...options })
          .pipe(Effect.catch(unread(threadId)), Effect.asVoid),
      ),
      delegatedTaskResultPending: Effect.fn("OrtresdThreads.delegatedTaskResultPending")(
        (childThreadId, taskId) =>
          threads
            .call("delegatedTaskResultPending", { childThreadId, taskId })
            .pipe(Effect.catch(unread(childThreadId)), answer(Schema.Boolean)),
      ),
      restartContinuationPending: Effect.fn("OrtresdThreads.restartContinuationPending")((run) =>
        threads
          .call("restartContinuationPending", run.id)
          .pipe(Effect.orDie, answer(Schema.Boolean)),
      ),
      awaitRestartContinuation: Effect.fn("OrtresdThreads.awaitRestartContinuation")((run) =>
        threads.call("awaitRestartContinuation", run.id).pipe(Effect.orDie, Effect.asVoid),
      ),
      // ortresd recovers both when it begins.
      recoverDelegatedTasks: Effect.void,
      resumeQueuedRuns: Effect.succeed(0),
    });
  }),
).pipe(Layer.provide(layerLink));

export const layerThreadManagement = Layer.effect(
  ThreadManagementService.ThreadManagementService,
  Effect.gen(function* () {
    const local = yield* ThreadManagementService.ThreadManagementService;
    const threads = yield* OrtresdThreads;
    return ThreadManagementService.ThreadManagementService.of({
      ...local,
      forceStopThread: Effect.fn("OrtresdThreads.forceStopThread")((input) =>
        threads
          .call("forceStopThread", input)
          .pipe(
            Effect.catch(
              failure(
                OrchestrationV2ForceStopThreadError,
                (cause) =>
                  new OrchestrationV2ForceStopThreadError({ threadId: input.threadId, cause }),
              ),
            ),
            answer(OrchestrationV2ForceStopThreadResult),
          ),
      ),
      stopWorkflow: Effect.fn("OrtresdThreads.stopWorkflow")(({ subagentId, threadId }) =>
        threads.call("stopWorkflow", { subagentId, threadId }).pipe(
          Effect.catch(
            failure(
              OrchestrationV2StopWorkflowError,
              (cause) =>
                new OrchestrationV2StopWorkflowError({
                  threadId,
                  subagentId,
                  reason: "stop-failed",
                  cause,
                }),
            ),
          ),
          Effect.asVoid,
        ),
      ),
    });
  }),
).pipe(Layer.provide(layerLink));

const Launched = Schema.Struct({
  threadId: ThreadId,
  resumed: Schema.Boolean,
  sequence: Schema.optionalKey(Schema.Int),
  publishThrough: Schema.Int,
});
const LaunchRefusal = Schema.Union([
  ThreadLaunchService.ThreadLaunchError,
  ThreadManagementService.ThreadManagementProviderInstanceDisabledError,
]);
const WorktreeBaseRefusal = Schema.Union([
  ThreadLaunchService.ThreadLaunchBaseRefError,
  ThreadLaunchService.ThreadLaunchBranchExistsError,
  ThreadLaunchService.ThreadLaunchBranchConflictError,
  ThreadLaunchService.ThreadLaunchNotRepositoryError,
  TaskFolderError,
]);
const PreparationRefusal = Schema.Union([
  Orchestrator.OrchestratorV2Error,
  ThreadManagementService.ThreadManagementProviderInstanceDisabledError,
]);
/** ThreadMessageIntake reads from the cause's class whether a refused launch stored its message. */
const decodeLaunchCause = Schema.decodeUnknownOption(
  Schema.Struct({
    cause: Schema.toCodecJson(
      Schema.Union([
        Orchestrator.OrchestratorV2Error,
        ThreadManagementService.ThreadManagementError,
      ]),
    ),
  }),
);

/**
 * Every launch, also of this server's scheduled tasks and MCP tools. ortresd carries it on when the
 * connection to it ends, and a repeat of the command answers the first launch.
 */
export const layerThreadLaunch = Layer.effect(
  ThreadLaunchService.ThreadLaunchService,
  Effect.gen(function* () {
    const threads = yield* OrtresdThreads;
    const management = yield* ThreadManagementService.ThreadManagementService;
    return ThreadLaunchService.ThreadLaunchService.of({
      launch: Effect.fn("OrtresdThreads.launch")(function* (input) {
        // The message may be stored: this operation says that nobody knows.
        const lost = (cause: unknown) =>
          new ThreadLaunchService.ThreadLaunchError({
            operation: "update-thread",
            commandId: input.commandId,
            projectId: input.projectId,
            ...(input.threadId === undefined ? {} : { threadId: input.threadId }),
            cause,
          });
        const { publishThrough, ...launched } = yield* threads.call("launch", input).pipe(
          Effect.catch((unanswered) =>
            failure(
              LaunchRefusal,
              lost,
            )(unanswered).pipe(
              Effect.mapError((error) => {
                const typed = decodeLaunchCause(unanswered.answered);
                return error._tag === "ThreadLaunchError" && Option.isSome(typed)
                  ? new ThreadLaunchService.ThreadLaunchError({
                      operation: error.operation,
                      commandId: error.commandId,
                      projectId: error.projectId,
                      ...(error.threadId === undefined ? {} : { threadId: error.threadId }),
                      cause: typed.value.cause,
                    })
                  : error;
              }),
            ),
          ),
          answer(Launched),
        );
        yield* threads.publishThrough(publishThrough);
        const projection = yield* management
          .getThreadProjection(launched.threadId)
          .pipe(Effect.mapError(lost));
        return { ...launched, projection };
      }),
      checkWorktreeBase: Effect.fn("OrtresdThreads.checkWorktreeBase")((input) =>
        threads.call("checkWorktreeBase", input).pipe(
          Effect.catch(
            failure(
              WorktreeBaseRefusal,
              (cause) =>
                new TaskFolderError({
                  operation: "plan",
                  detail: "Could not check the base of the new worktree. Try again.",
                  cause,
                }),
            ),
          ),
          Effect.asVoid,
        ),
      ),
      // Only a known answer is true.
      isNonGitProject: Effect.fn("OrtresdThreads.isNonGitProject")((projectId) =>
        threads.call("isNonGitProject", projectId).pipe(
          Effect.orElseSucceed(() => false),
          answer(Schema.Boolean),
        ),
      ),
      retryPreparation: Effect.fn("OrtresdThreads.retryPreparation")(
        ({ commandId, runId, threadId }) =>
          threads.call("retryPreparation", { commandId, runId, threadId }).pipe(
            Effect.catch(
              failure(
                PreparationRefusal,
                (cause) =>
                  new Orchestrator.OrchestratorDispatchError({
                    commandId,
                    commandType: "prepared-run.retry",
                    cause,
                  }),
              ),
            ),
            dispatched(threads),
          ),
      ),
      // ortresd fails the run itself. If it stopped, its recovery does.
      prepareRun: Effect.fn("OrtresdThreads.prepareRun")(({ commandId, runId, threadId }) =>
        threads.call("prepareRun", { commandId, runId, threadId }).pipe(
          Effect.catch((cause) =>
            Effect.logWarning("ortresd did not prepare the workspace of a run", {
              threadId,
              runId,
              cause,
            }),
          ),
          Effect.asVoid,
        ),
      ),
    });
  }),
).pipe(Layer.provide(layerLink));

/** The setups of ortresd's launches. This server starts none. */
export const layerWorktreeSetupTracker = Layer.effect(
  WorktreeSetupTracker.WorktreeSetupTracker,
  Effect.gen(function* () {
    const threads = yield* OrtresdThreads;
    const stream: WorktreeSetupTracker.WorktreeSetupTracker["Service"]["stream"] = (threadId) =>
      threads.started.pipe(
        Effect.map((ortresd) => ortresd["internal.orchestration.worktreeSetup"]({ threadId })),
        Stream.unwrap,
        Stream.orDie,
      );
    return WorktreeSetupTracker.WorktreeSetupTracker.of({
      stream,
      cancel: Effect.fn("OrtresdThreads.cancelSetup")((threadId) =>
        threads.call("cancelSetup", { threadId }).pipe(Effect.orDie, answer(Schema.Boolean)),
      ),
      get: dies("WorktreeSetupTracker.get"),
      begin: dies("WorktreeSetupTracker.begin"),
      update: dies("WorktreeSetupTracker.update"),
      stage: dies("WorktreeSetupTracker.stage"),
      stageStatus: dies("WorktreeSetupTracker.stageStatus"),
      appendTail: dies("WorktreeSetupTracker.appendTail"),
      finish: dies("WorktreeSetupTracker.finish"),
      markUncancellable: dies("WorktreeSetupTracker.markUncancellable"),
    });
  }),
).pipe(Layer.provide(layerLink));

/** The sessions of ortresd. This server holds none, so `get` finds none. */
export const layerProviderSessionManager = Layer.effect(
  ProviderSessionManager.ProviderSessionManagerV2,
  Effect.gen(function* () {
    const threads = yield* OrtresdThreads;
    return ProviderSessionManager.ProviderSessionManagerV2.of({
      shutdown: threads.stop,
      get: Effect.fn("OrtresdThreads.get")(() => Effect.succeedNone),
      isLive: Effect.fn("OrtresdThreads.isLive")((providerSessionId) =>
        threads
          .call("sessions.isLive", providerSessionId)
          .pipe(Effect.orDie, answer(Schema.Boolean)),
      ),
      close: Effect.fn("OrtresdThreads.close")((providerSessionId) =>
        threads.call("sessions.close", providerSessionId).pipe(
          Effect.catch(
            failure(
              ProviderSessionManager.ProviderSessionManagerV2Error,
              (cause) =>
                new ProviderSessionManager.ProviderSessionCloseError({
                  providerSessionId,
                  cause,
                }),
            ),
          ),
          Effect.asVoid,
        ),
      ),
      closeInstance: Effect.fn("OrtresdThreads.closeInstance")((instanceId) =>
        threads.call("sessions.closeInstance", instanceId).pipe(Effect.orDie, Effect.asVoid),
      ),
      release: Effect.fn("OrtresdThreads.release")((input) =>
        threads.call("sessions.release", input).pipe(
          Effect.catch(
            failure(
              ProviderSessionManager.ProviderSessionManagerV2Error,
              (cause) =>
                new ProviderSessionManager.ProviderSessionReleaseError({
                  providerSessionId: input.providerSessionId,
                  reason: input.reason,
                  cause,
                }),
            ),
          ),
          Effect.asVoid,
        ),
      ),
      stillClosing: Effect.fn("OrtresdThreads.stillClosing")((instanceIds) =>
        threads
          .call("sessions.stillClosing", instanceIds)
          .pipe(Effect.orDie, answer(Schema.Boolean)),
      ),
      subscribePromptSuggestion: (threadId) =>
        threads.started.pipe(
          Effect.map((ortresd) => ortresd["internal.orchestration.promptSuggestion"]({ threadId })),
          Stream.unwrap,
          Stream.orDie,
        ),
      open: dies("ProviderSessionManager.open"),
      detach: dies("ProviderSessionManager.detach"),
      releaseUnlessBusy: dies("ProviderSessionManager.releaseUnlessBusy"),
      otherWorkingThreads: dies("ProviderSessionManager.otherWorkingThreads"),
      forgetLoadedProviderThread: dies("ProviderSessionManager.forgetLoadedProviderThread"),
    });
  }),
).pipe(Layer.provide(layerLink));

/**
 * Starts ortresd's reactors once this server is in charge, as its own would. They need this server,
 * so ortresd refuses while it cannot reach it, and starting them again changes nothing.
 */
export const layerThreadReactors = Layer.effect(
  PullRequestSyncReactor.PullRequestSyncReactor,
  Effect.gen(function* () {
    const threads = yield* OrtresdThreads;
    yield* forkParked(
      threads.call("reactors.start", null).pipe(
        Effect.tapError((cause) =>
          Effect.logWarning("ortresd did not start to act on its threads; retrying", { cause }),
        ),
        Effect.retry(Schedule.spaced(FOLLOW_RETRY)),
        Effect.ignore,
      ),
    );
    return PullRequestSyncReactor.PullRequestSyncReactor.of({
      start: dies("PullRequestSyncReactor.start"),
      drain: Effect.void,
      requestSync: Effect.fn("OrtresdThreads.requestSync")((key) =>
        threads.call("reactors.syncPullRequest", key).pipe(
          // Its next sweep reads the pull request.
          Effect.catch((cause) =>
            Effect.logWarning("ortresd did not take a request to read a pull request", { cause }),
          ),
          Effect.asVoid,
        ),
      ),
    });
  }),
).pipe(Layer.provide(layerLink));

const isCommandOutputError = Schema.is(OrchestrationV2CommandOutputError);

export const layerCommandOutputHub = Layer.effect(
  CommandOutputHub.CommandOutputHub,
  Effect.gen(function* () {
    const threads = yield* OrtresdThreads;
    return CommandOutputHub.CommandOutputHub.of({
      append: dies("CommandOutputHub.append"),
      finish: dies("CommandOutputHub.finish"),
      subscribe: ({ itemId, threadId }) =>
        threads.started.pipe(
          Effect.map((ortresd) =>
            ortresd["internal.orchestration.commandOutput"]({ threadId, itemId }),
          ),
          Stream.unwrap,
          Stream.mapError((cause) =>
            isCommandOutputError(cause)
              ? cause
              : new OrchestrationV2CommandOutputError({
                  threadId,
                  message: "The connection to ortresd, which runs this command, ended.",
                  cause,
                }),
          ),
        ),
    });
  }),
).pipe(Layer.provide(layerLink));

const NOTHING_IMPORTED = Effect.succeed({ importedThreadCount: 0, importedMessageCount: 0 });

export const layerLegacyV1ThreadImporter = Layer.effect(
  LegacyV1ThreadImporter.LegacyV1ThreadImporter,
  Effect.gen(function* () {
    const threads = yield* OrtresdThreads;
    return LegacyV1ThreadImporter.LegacyV1ThreadImporter.of({
      // ortresd imports what waits when it begins, so there is no import to announce here.
      pendingThreadCount: Effect.succeed(0),
      reconcileShells: NOTHING_IMPORTED,
      importPendingTranscripts: NOTHING_IMPORTED,
      ensureTranscript: Effect.fn("OrtresdThreads.ensureTranscript")((threadId) =>
        threads.call("ensureTranscript", threadId).pipe(
          Effect.catch(
            failure(
              LegacyV1ThreadImporter.LegacyV1ThreadImportError,
              (cause) =>
                new LegacyV1ThreadImporter.LegacyV1ThreadImportError({
                  operation: "import",
                  threadId,
                  cause,
                }),
            ),
          ),
          answer(ImportSummary),
        ),
      ),
    });
  }),
).pipe(Layer.provide(layerLink));

/** Starting the threads is ortresd's own recovery, and stopping them its own preparation. */
export const layerProviderRuntimeRecovery = Layer.effect(
  ProviderRuntimeRecoveryService.ProviderRuntimeRecoveryService,
  Effect.gen(function* () {
    const threads = yield* OrtresdThreads;
    const config = yield* ServerConfig.ServerConfig;
    const loggers = yield* Effect.serviceOption(ProviderEventLoggers.ProviderEventLoggers);
    const context = yield* Effect.context<
      | OrtresdInternal.OrtresdThreadCalls
      | Path.Path
      | ProviderInstanceRegistry.ProviderInstanceRegistry
      | ProviderRegistry.ProviderRegistry
      | Scope.Scope
      | SqlClient.SqlClient
    >();
    const nothing = {
      terminalizedRuns: 0,
      stoppedSessions: 0,
      closedRequests: 0,
      retiredEffects: 0,
      requeuedEffects: 0,
    };
    return ProviderRuntimeRecoveryService.ProviderRuntimeRecoveryService.of({
      reconcile: Effect.fn("OrtresdThreads.reconcile")(() => Effect.succeed(nothing)),
      prepareForShutdown: Effect.void,
      recover: Effect.gen(function* () {
        yield* OrtresdProviderInstances.follow;
        const { command, entrypoint } = yield* resolveSelfInvocation();
        yield* threads.begin({
          agents: {
            paths: {
              cwd: config.cwd,
              baseDir: config.baseDir,
              stateDir: config.stateDir,
              providerStatusCacheDir: config.providerStatusCacheDir,
              attachmentsDir: config.attachmentsDir,
            },
            selfInvocation: { command, ...(entrypoint === undefined ? {} : { entrypoint }) },
            legacySubagentThreadIds: yield* readLegacySubagentThreadIds,
            nativeEvents: Option.exists(loggers, ({ native }) => native !== undefined),
          },
          worktreesDir: config.worktreesDir,
          homeDirectory: yield* HostProcess.HomeDirectory,
        });
        return nothing;
      }).pipe(Effect.orDie, Effect.provide(context)),
    });
  }),
).pipe(Layer.provide([layerLink, OrtresdInternal.layerFromConfig]));
