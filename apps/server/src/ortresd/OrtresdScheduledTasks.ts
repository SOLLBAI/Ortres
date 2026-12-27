import {
  CommandId,
  MessageId,
  ModelSelection,
  OrchestrationV2Actor,
  OrchestrationV2CreationSource,
  ProjectId,
  ProviderInteractionMode,
  RuntimeMode,
  ScheduledTask,
  ScheduledTaskError,
  ScheduledTaskId,
  SecretRef,
  ThreadId,
} from "@ortres/contracts";
import * as Cause from "effect/Cause";
import * as Context from "effect/Context";
import * as Deferred from "effect/Deferred";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";
import * as RpcClientError from "effect/rpc/RpcClientError";

import * as ThreadLaunchService from "../orchestration-v2/ThreadLaunchService.ts";
import * as ThreadManagementService from "../orchestration-v2/ThreadManagementService.ts";
import * as ManagedPolicy from "../policy/ManagedPolicy.ts";
import * as ManagedProjectFolders from "../project/ManagedProjectFolders.ts";
import * as ScheduledTaskService from "../scheduledTasks/ScheduledTaskService.ts";
import * as SecretRequests from "../secrets/SecretRequests.ts";
import { forkParked } from "../serverActivation.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";
import { wireInput } from "./OrtresdTables.ts";

/**
 * When ortresd started this server it is the one scheduler and the one writer of the scheduled
 * task tables. This server keeps the reads and the webhook route, sends every change there, and
 * does for ortresd what needs threads, projects and secrets.
 */

type Handlers = Readonly<Record<string, (payload: unknown) => Effect.Effect<unknown>>>;

/** What ortresd asks of the running service's collaborators, filled once they are built. */
const Collaborators = Context.Reference<{ handlers: Handlers | null }>(
  "ortres/ortresd/OrtresdScheduledTasks/Collaborators",
  { defaultValue: () => ({ handlers: null }) },
);

const REQUESTS = [
  "scheduledTaskReady",
  "scheduledTaskLaunch",
  "scheduledTaskSend",
  "scheduledTaskProjectFolder",
  "scheduledTaskConsumeSecret",
  "scheduledTaskWebhookOrigin",
] as const;

export const makeHandlers = Effect.gen(function* () {
  const collaborators = yield* Collaborators;
  return Object.fromEntries(
    REQUESTS.map((tag) => [
      tag,
      (payload: unknown) =>
        Effect.suspend(() => {
          const handler = collaborators.handlers?.[tag];
          return handler === undefined
            ? Effect.die("Scheduled tasks are not ready yet")
            : handler(payload);
        }),
    ]),
  ) as Handlers;
});

const decodeLaunch = Schema.decodeUnknownEffect(
  Schema.Struct({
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
  }),
);
const decodeSend = Schema.decodeUnknownEffect(
  Schema.Struct({
    projectId: ProjectId,
    commandId: CommandId,
    threadId: ThreadId,
    messageId: MessageId,
    scheduledTaskId: ScheduledTaskId,
    text: Schema.String,
    freshContext: Schema.optionalKey(Schema.Boolean),
    createdBy: OrchestrationV2Actor,
    creationSource: OrchestrationV2CreationSource,
  }),
);
const decodeProject = Schema.decodeUnknownEffect(Schema.Struct({ projectId: ProjectId }));
const decodeSecret = Schema.decodeUnknownEffect(
  Schema.Struct({ ref: SecretRef, projectId: ProjectId }),
);

const makeCollaboratorHandlers = Effect.gen(function* () {
  const launches = yield* ThreadLaunchService.ThreadLaunchService;
  const threads = yield* ThreadManagementService.ThreadManagementService;
  const folders = yield* ManagedProjectFolders.ManagedProjectFolders;
  const secrets = yield* SecretRequests.SecretRequests;
  const webhookOrigin = yield* ScheduledTaskService.ScheduledTaskWebhookOrigin;
  return {
    scheduledTaskReady: () => Effect.succeed(true),
    scheduledTaskLaunch: (payload) =>
      decodeLaunch(payload).pipe(
        Effect.flatMap((input) =>
          launches.launch({
            ...input,
            initialMessage: { ...input.initialMessage, attachments: [] },
          }),
        ),
        Effect.map((launched) => ({ threadId: launched.threadId })),
        Effect.catchCause((cause) =>
          Effect.succeed({ error: ScheduledTaskService.dispatchErrorMessage(cause) }),
        ),
      ),
    scheduledTaskSend: (payload) =>
      decodeSend(payload).pipe(
        Effect.flatMap((input) =>
          threads.sendToThread({ ...input, attachments: [], mode: "queue" }),
        ),
        Effect.as({}),
        Effect.catchCause((cause) =>
          Effect.succeed({
            error: ScheduledTaskService.dispatchErrorMessage(cause),
            notFound:
              (Cause.squash(cause) as { readonly _tag?: unknown } | null)?._tag ===
              "ThreadManagementThreadNotFoundError",
          }),
        ),
      ),
    scheduledTaskProjectFolder: (payload) =>
      decodeProject(payload).pipe(
        Effect.orDie,
        Effect.flatMap(({ projectId }) =>
          Effect.all({
            scratch: folders.isScratchProject(projectId),
            nonGit: launches.isNonGitProject(projectId),
          }),
        ),
      ),
    scheduledTaskConsumeSecret: (payload) =>
      decodeSecret(payload).pipe(
        Effect.orDie,
        Effect.flatMap((input) => secrets.consume(input)),
        Effect.map((secret) => ({ secret })),
        Effect.catch((error) => Effect.succeed({ error: error.message })),
      ),
    scheduledTaskWebhookOrigin: () => webhookOrigin,
  } satisfies Record<(typeof REQUESTS)[number], Handlers[string]>;
});

/** Past every step of a change but a launch, which has no limit. */
const CHANGE_TIMEOUT = Duration.seconds(45);
const ACTIVATE_RETRY = Duration.seconds(2);
const UNCONFIRMED =
  "The change to the scheduled task could not be confirmed. Read the task before trying again.";

const isUnanswered = Schema.is(RpcClientError.RpcClientError);

const unanswered = (taskId: ScheduledTaskId | undefined, cause: unknown) =>
  new ScheduledTaskError({
    message: UNCONFIRMED,
    ...(taskId === undefined ? {} : { taskId }),
    cause,
  });

/** The `ManagedPolicy` fields ortresd's service reads. */
function wirePolicy(policy: ManagedPolicy.ManagedPolicy["Service"]) {
  const { document, summary } = policy;
  return wireInput({
    document:
      document === undefined
        ? null
        : {
            organization: document.organization,
            limits: { webhookTasks: document.limits?.webhookTasks },
          },
    summary:
      summary === undefined
        ? null
        : {
            organization: summary.organization,
            limits: { maxRuntimeMode: summary.limits?.maxRuntimeMode },
          },
  });
}

/**
 * Asks ortresd to take over. Only its deferral lets this server schedule and write itself, so
 * anything else is asked again.
 */
const activate = Effect.fn("OrtresdScheduledTasks.activate")(function* (policy: unknown) {
  const ortresd = yield* OrtresdInternal.OrtresdInternal;
  while (true) {
    const exit = yield* Effect.exit(ortresd["internal.scheduledTasks.activate"]({ policy }));
    if (exit._tag === "Success") return true;
    if (OrtresdInternal.isDeferral(exit.cause)) return false;
    yield* Effect.logWarning("Could not hand the scheduled tasks to ortresd", {
      cause: exit.cause,
    });
    yield* Effect.sleep(ACTIVATE_RETRY);
  }
});

/** `ScheduledTaskService` over the one that reads and writes here. */
const layerProxy = (owned: Deferred.Deferred<boolean>) =>
  Layer.effect(
    ScheduledTaskService.ScheduledTaskService,
    Effect.gen(function* () {
      const here = yield* ScheduledTaskService.ScheduledTaskService;
      const ortresd = yield* OrtresdInternal.OrtresdInternal;
      const collaborators = yield* Collaborators;
      collaborators.handlers = yield* makeCollaboratorHandlers;

      const byOwner = <A, E>(
        there: Effect.Effect<A, E>,
        local: Effect.Effect<A, E>,
      ): Effect.Effect<A, E> =>
        Deferred.await(owned).pipe(Effect.flatMap((owns) => (owns ? there : local)));

      const answered = <A>(
        write: Effect.Effect<A, ScheduledTaskError | RpcClientError.RpcClientError>,
        taskId: ScheduledTaskId | undefined,
      ): Effect.Effect<A, ScheduledTaskError> =>
        write.pipe(
          Effect.catch((error) =>
            Effect.fail(isUnanswered(error) ? unanswered(taskId, error) : error),
          ),
        );

      const change = <A>(
        write: Effect.Effect<A, ScheduledTaskError | RpcClientError.RpcClientError>,
        taskId: ScheduledTaskId | undefined,
      ) =>
        answered(write, taskId).pipe(
          Effect.timeoutOrElse({
            duration: CHANGE_TIMEOUT,
            orElse: () =>
              Effect.fail(unanswered(taskId, new Error("ortresd did not answer in time"))),
          }),
        );

      return ScheduledTaskService.ScheduledTaskService.of({
        list: here.list,
        listWebhookDeliveries: here.listWebhookDeliveries,
        getWebhookDelivery: here.getWebhookDelivery,
        subscribeList: () =>
          Stream.unwrap(
            Effect.map(Deferred.await(owned), (owns) =>
              owns
                ? ortresd["internal.scheduledTasks.streamChanges"]().pipe(
                    Stream.mapEffect(() => here.list()),
                    Stream.catchCause((cause) => {
                      const error = Cause.findErrorOption(cause);
                      return Option.isSome(error) && isUnanswered(error.value)
                        ? Stream.fail(
                            new ScheduledTaskError({
                              message: "The task list stopped updating.",
                              cause: error.value,
                            }),
                          )
                        : Stream.failCause(cause as Cause.Cause<ScheduledTaskError>);
                    }),
                  )
                : here.subscribeList(),
            ),
          ),
        upsert: (input) =>
          byOwner(
            change(ortresd["internal.scheduledTasks.upsert"](wireInput(input)), input.id),
            here.upsert(input),
          ),
        setEnabled: (input) =>
          byOwner(
            change(ortresd["internal.scheduledTasks.setEnabled"](input), input.id),
            here.setEnabled(input),
          ),
        delete: (input) =>
          byOwner(
            change(ortresd["internal.scheduledTasks.delete"](input), input.id),
            here.delete(input),
          ),
        deleteForThread: (threadId) =>
          byOwner(
            change(
              ortresd["internal.scheduledTasks.deleteForThread"]({ threadId }),
              undefined,
            ).pipe(Effect.asVoid),
            here.deleteForThread(threadId),
          ),
        moveThreadTasks: (input) =>
          byOwner(
            change(ortresd["internal.scheduledTasks.moveThreadTasks"](input), undefined).pipe(
              Effect.asVoid,
            ),
            here.moveThreadTasks(input),
          ),
        runNow: (input) =>
          byOwner(
            answered(ortresd["internal.scheduledTasks.runNow"](input), input.id),
            here.runNow(input),
          ),
        rotateWebhookToken: (input) =>
          byOwner(
            change(ortresd["internal.scheduledTasks.rotateWebhookToken"](input), input.id),
            here.rotateWebhookToken(input),
          ),
        triggerWebhook: (request) =>
          byOwner(
            change(
              ortresd["internal.scheduledTasks.triggerWebhook"]({
                hookId: request.hookId,
                token: request.token,
                method: request.method,
                path: request.path,
                query: request.query,
                headers: request.headers,
                body: request.body,
                bodyText: request.bodyText,
                ...(request.relayDeliveryId === undefined
                  ? {}
                  : { relayDeliveryId: request.relayDeliveryId }),
                ...(request.receivedAt === undefined ? {} : { receivedAt: request.receivedAt }),
              }),
              undefined,
            ),
            here.triggerWebhook(request),
          ),
      });
    }),
  );

/**
 * Holds back the local service's recovery and scheduler until ortresd said whose they are. It
 * asks once this server's own startup recovery is done, which ortresd's runs must not precede.
 */
const layerGate = (owned: Deferred.Deferred<boolean>) =>
  Layer.effect(
    ScheduledTaskService.ScheduledTaskBackground,
    Effect.gen(function* () {
      const ortresd = yield* OrtresdInternal.OrtresdInternal;
      const policy = wirePolicy(yield* ManagedPolicy.ManagedPolicy);
      return (start) =>
        forkParked(
          activate(policy).pipe(
            Effect.provideService(OrtresdInternal.OrtresdInternal, ortresd),
            Effect.tap((owns) => Deferred.succeed(owned, owns)),
            Effect.flatMap((owns) => (owns ? Effect.void : start)),
          ),
        );
    }),
  );

/** `local`, with every change and its background work sent to whoever owns the tables. */
export const layerOver = <E, R>(
  local: Layer.Layer<ScheduledTaskService.ScheduledTaskService, E, R>,
) =>
  Layer.unwrap(
    Effect.map(Deferred.make<boolean>(), (owned) =>
      layerProxy(owned).pipe(Layer.provide(local.pipe(Layer.provide(layerGate(owned))))),
    ),
  );

/** `ScheduledTaskService`, run by ortresd when it started this server. */
export const layerScheduledTaskService = Layer.unwrap(
  Effect.map(
    OrtresdInternal.OrtresdInternalConfig,
    Option.match({
      onNone: () => ScheduledTaskService.layer,
      onSome: () =>
        layerOver(ScheduledTaskService.layer).pipe(Layer.provide(OrtresdInternal.layerFromConfig)),
    }),
  ),
);
