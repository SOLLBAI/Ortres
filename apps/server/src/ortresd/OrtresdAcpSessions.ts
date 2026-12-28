import {
  ProviderSetupError,
  type ProviderInstanceId,
  type ProviderSessionId,
  type ThreadId,
} from "@ortres/contracts";
import { AcpRegistrySessionHost } from "@ortres/provider-acp-registry/server";
import * as AcpRegistryRuntimeCoordinator from "@ortres/provider-acp-registry/server/AcpRegistryRuntimeCoordinator";
import * as AcpRegistrySupport from "@ortres/provider-acp-registry/server/AcpRegistrySupport";
import * as McpProviderSessions from "@ortres/provider-core/server/McpProviderSessions";
import type { McpProviderSessionConfig } from "@ortres/provider-core/server/mcpSession";
import * as ProviderAdapter from "@ortres/provider-core/server/ProviderAdapter";
import * as ProviderContinuationRequests from "@ortres/provider-core/server/ProviderContinuationRequests";
import * as ProviderEventLoggers from "@ortres/provider-core/server/ProviderEventLoggers";
import * as ProviderHost from "@ortres/provider-core/server/ProviderHost";
import type { SelfInvocation } from "@ortres/shared/nodeRuntime";
import { legacyEnvName } from "@ortres/shared/ortresEnv";
import * as Cause from "effect/Cause";
import * as Clock from "effect/Clock";
import * as Config from "effect/Config";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as FiberMap from "effect/FiberMap";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";
import * as Scope from "effect/Scope";
import * as Stream from "effect/Stream";
import * as SqlClient from "effect/sql/SqlClient";

import * as SqlitePersistence from "../persistence/Sqlite.ts";
import { readLegacySubagentThreadIds } from "../provider/legacySubagentThreadIds.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";

/** Runs new ACP Registry sessions in ortresd. Off unless the variable is set. */
const enabled = Config.Boolean("ORTRES_RUST_ACP").pipe(Config.withDefault(false), Effect.orDie);

const CONNECT_TIMEOUT = "10 seconds";
/** ortresd ends an agent's whole process tree before it answers. */
const CLOSE_TIMEOUT = "30 seconds";
/** How long a tool's answer to the agent may wait for ortresd to learn of it. */
const MIRROR_TIMEOUT = "2 seconds";
/** `ortresd __agent-guard` has ended the agents of a killed ortresd by then. */
const AGENTS_END_WITHIN_MILLIS = 5_000;

const SIDECAR_VARIABLES = new Set(
  ["ORTRES_SIDECAR_SECRET", "ORTRES_ORTRESD_URL"].flatMap((name) => [name, legacyEnvName(name)]),
);

/** This server's environment for an agent of ortresd's, without what the two servers share. */
export const wireEnvironment = (environment: NodeJS.ProcessEnv): Record<string, string> =>
  Object.fromEntries(
    Object.entries(environment).flatMap(([name, value]) =>
      value === undefined || SIDECAR_VARIABLES.has(name) ? [] : [[name, value.toWellFormed()]],
    ),
  );

class OrtresdLostError extends Schema.TaggedError<OrtresdLostError>()("OrtresdLostError", {}) {
  override get message(): string {
    return "The connection to ortresd, which ran this agent, ended.";
  }
}

const isLost = Schema.is(OrtresdLostError);
const isAdapterError = Schema.is(ProviderAdapter.ProviderAdapterV2Error);
const isSetupError = Schema.is(ProviderSetupError);

/**
 * `value` as ortresd reads it: dates as ISO text, no `undefined`, and half an emoji replaced,
 * because the Rust JSON parser refuses one.
 */
export const wireJson = (value: unknown): unknown =>
  JSON.parse(
    JSON.stringify(value ?? null, (_key, item: unknown) =>
      typeof item === "string" ? item.toWellFormed() : item,
    ),
  );

const wireMcpSession = (config: McpProviderSessionConfig) => {
  // An Effect; no ACP session reads it.
  const { hasPendingWake: _, capabilities, ...session } = config;
  return wireJson({
    ...session,
    ...(capabilities === undefined ? {} : { capabilities: [...capabilities] }),
  }) as Record<string, unknown>;
};

interface Link {
  readonly lost: Deferred.Deferred<never, OrtresdLostError>;
}

interface Services {
  readonly catalog: AcpRegistrySupport.AcpRegistryCatalog["Service"];
  readonly loggers: ProviderEventLoggers.ProviderEventLoggers["Service"];
  readonly paths: ProviderHost.ProviderHostPaths;
  readonly selfInvocation: SelfInvocation;
  readonly coordinator:
    | AcpRegistryRuntimeCoordinator.AcpRegistryRuntimeCoordinator["Service"]
    | undefined;
  readonly continuations: {
    readonly offer: (
      request: ProviderContinuationRequests.ProviderContinuationRequest,
    ) => Effect.Effect<void>;
  };
}

const make = Effect.gen(function* () {
  const client = yield* OrtresdInternal.OrtresdInternal;
  const sql = yield* SqlClient.SqlClient;
  const mcpSessions = yield* McpProviderSessions.McpProviderSessions;
  const scope = yield* Effect.scope;

  let linking: Deferred.Deferred<Option.Option<Link>> | undefined;
  let lostAt: number | undefined;
  /** The session in ortresd that runs each thread. */
  const hosted = new Map<
    ThreadId,
    { readonly owner: ProviderSessionId; readonly instanceId: ProviderInstanceId }
  >();
  const continuationThreads = new Map<number, ThreadId>();
  /** Holds what `resolve` made for agents that run, such as their temp folders. */
  let resolvedAgents = yield* Scope.fork(scope);
  /** The same for the agent of each sign-in that runs, by its id. */
  const signInScopes = new Map<string, Scope.Closeable>();

  const untilLost = <A, E, R>(link: Link, effect: Effect.Effect<A, E, R>) =>
    Effect.raceFirst(effect, Deferred.await(link.lost));

  /** For a call whose result nobody can act on. */
  const settle = <A, E, R>(link: Link, action: string, effect: Effect.Effect<A, E, R>) =>
    untilLost(link, effect).pipe(
      Effect.asVoid,
      Effect.catchCause((cause) =>
        Cause.hasInterruptsOnly(cause) || isLost(Cause.squash(cause))
          ? Effect.void
          : Effect.logWarning("ortresd failed an ACP agent request", { action, cause }),
      ),
    );

  const offerContinuation = (
    link: Link,
    services: Services,
    message: Extract<OrtresdInternal.AcpRegistryMessage, { _tag: "ContinuationRequest" }>,
  ) => {
    const { _tag, id, dispatchIfCurrent, clearIfCurrent, onRunEndedWithoutStarting, ...request } =
      message;
    continuationThreads.set(id, request.threadId);
    // ortresd holds the request as current from its one value to the end of the stream.
    const dispatch = Effect.fn("OrtresdAcpSessions.dispatchIfCurrent")(function* <A, E, R>(
      effect: Effect.Effect<A, E, R>,
    ) {
      let exit: Exit.Exit<A, E> | undefined;
      yield* settle(
        link,
        "dispatchContinuation",
        client["internal.acpRegistry.dispatchContinuation"]({ id }).pipe(
          Stream.runForEach(() =>
            Effect.gen(function* () {
              exit = yield* Effect.exit(effect);
              yield* client["internal.acpRegistry.continuationDispatched"]({
                id,
                ...(Exit.isSuccess(exit) ? {} : { error: Cause.pretty(exit.cause) }),
              });
            }),
          ),
        ),
      );
      return exit === undefined ? Option.none<A>() : Option.some(yield* exit);
    });
    return services.continuations.offer({
      ...request,
      ...(dispatchIfCurrent ? { dispatchIfCurrent: dispatch } : {}),
      ...(clearIfCurrent
        ? {
            clearIfCurrent: () =>
              settle(
                link,
                "clearContinuation",
                client["internal.acpRegistry.clearContinuation"]({ id }),
              ),
          }
        : {}),
      ...(onRunEndedWithoutStarting
        ? {
            onRunEndedWithoutStarting: () =>
              settle(
                link,
                "continuationRunEndedWithoutStarting",
                client["internal.acpRegistry.continuationRunEndedWithoutStarting"]({ id }),
              ),
          }
        : {}),
    });
  };

  const open = Effect.fn("OrtresdAcpSessions.connect")(function* (services: Services) {
    const { catalog, coordinator, loggers, selfInvocation } = services;
    const link: Link = { lost: yield* Deferred.make<never, OrtresdLostError>() };
    const connected = yield* Deferred.make<boolean>();
    const signIns = yield* FiberMap.make<ProviderInstanceId>().pipe(Scope.provide(scope));

    const handle = (
      message: OrtresdInternal.AcpRegistryMessage,
    ): Effect.Effect<unknown, never, never> => {
      switch (message._tag) {
        case "Connected":
          return Deferred.succeed(connected, true);
        case "Resolve": {
          const { signInId } = message;
          const owner = signInId === undefined ? resolvedAgents : signInScopes.get(signInId);
          // That sign-in is over, so nobody waits for its agent.
          if (owner === undefined) return Effect.void;
          return catalog.resolve(message.settings, message.cwd, message.environment).pipe(
            Scope.provide(owner),
            Effect.match({
              onSuccess: (agent) => ({ agent: wireJson(agent) }),
              onFailure: ({ reason, detail }) => ({ error: { reason, detail } }),
            }),
            Effect.flatMap((answer) =>
              client["internal.acpRegistry.resolved"]({ id: message.id, ...answer }),
            ),
            (answered) => settle(link, "resolved", answered),
            Effect.forkIn(signInId === undefined ? scope : owner),
          );
        }
        case "ContinuationRequest":
          return offerContinuation(link, services, message);
        case "NativeEvent":
          return loggers.native?.write(message.event, message.threadId) ?? Effect.void;
        case "AvailableCommands":
          return (
            coordinator?.publishAvailableCommands(message.instanceId, message.commands) ??
            Effect.void
          );
        case "LiveConfiguration":
          return (
            coordinator?.publishLiveConfiguration(message.instanceId, message.configuration) ??
            Effect.void
          );
        case "UrlAuthAction": {
          const { instanceId, action } = message;
          if (coordinator === undefined) return Effect.void;
          if (action === null) return FiberMap.remove(signIns, instanceId);
          const elicitationId = action.elicitationId;
          return FiberMap.run(
            signIns,
            instanceId,
            coordinator.requestUrlAuthentication(instanceId, action).pipe(
              Effect.flatMap((accepted) =>
                accepted
                  ? settle(
                      link,
                      "acceptUrlAuthentication",
                      client["internal.acpRegistry.acceptUrlAuthentication"]({
                        instanceId,
                        elicitationId,
                      }),
                    )
                  : Effect.void,
              ),
            ),
          );
        }
      }
    };

    const legacySubagentThreadIds = yield* readLegacySubagentThreadIds.pipe(
      Effect.provideService(SqlClient.SqlClient, sql),
    );
    const running = yield* client["internal.acpRegistry.connect"]({
      paths: services.paths,
      selfInvocation: {
        command: selfInvocation.command,
        ...(selfInvocation.entrypoint === undefined
          ? {}
          : { entrypoint: selfInvocation.entrypoint }),
      },
      legacySubagentThreadIds,
      nativeEvents: loggers.native !== undefined,
    }).pipe(
      Stream.runForEach(handle),
      Effect.exit,
      Effect.flatMap((exit) =>
        Effect.gen(function* () {
          const failure = Exit.isFailure(exit) ? { cause: exit.cause } : {};
          if (!(yield* Deferred.isDone(connected))) {
            yield* Effect.logWarning(
              "ortresd cannot run ACP agents, so this server runs them",
              failure,
            );
            yield* Deferred.succeed(connected, false);
            return;
          }
          lostAt = yield* Clock.currentTimeMillis;
          yield* Deferred.fail(link.lost, new OrtresdLostError());
          yield* FiberMap.clear(signIns);
          yield* Effect.logWarning(
            "The connection to ortresd's ACP agents ended, so this server runs new sessions",
            failure,
          );
        }),
      ),
      Effect.forkIn(scope),
    );
    const answer = yield* Deferred.await(connected).pipe(Effect.timeoutOption(CONNECT_TIMEOUT));
    if (Option.isNone(answer)) {
      // Interrupted first: a late answer must not leave a connection that nobody uses.
      running.interruptUnsafe();
      yield* Effect.logWarning(
        "ortresd did not answer in time to run ACP agents, so this server runs them",
      );
    }
    return Option.getOrElse(answer, () => false) ? Option.some(link) : Option.none<Link>();
  });

  /** Asked once: ortresd never restarts under a living server. */
  const linked = (services: Services) =>
    Effect.suspend(() => {
      if (linking !== undefined) return Deferred.await(linking);
      const opening = Deferred.makeUnsafe<Option.Option<Link>>();
      linking = opening;
      return open(services).pipe(
        Deferred.into(opening),
        Effect.forkIn(scope),
        Effect.andThen(Deferred.await(opening)),
      );
    }).pipe(Effect.map(Option.filter(() => lostAt === undefined)));

  const linkOf = Effect.fnUntraced(function* (threadId: ThreadId) {
    const session = hosted.get(threadId);
    if (session === undefined || linking === undefined) return Option.none<Link>();
    // A thread that moved to another provider can get its new tool session before the old agent closes.
    const config = yield* mcpSessions.read(threadId);
    if (config !== undefined && config.providerInstanceId !== session.instanceId) {
      return Option.none<Link>();
    }
    return Option.filter(yield* Deferred.await(linking), () => lostAt === undefined);
  });

  /** Runs `send` for a thread that ortresd runs. `None`: not one, or no answer in time. */
  const mirror = Effect.fn("OrtresdAcpSessions.mirror")(function* <A, E>(
    threadId: ThreadId,
    action: string,
    send: Effect.Effect<A, E>,
  ) {
    const link = yield* linkOf(threadId);
    if (Option.isNone(link)) return Option.none<A>();
    return yield* untilLost(link.value, send).pipe(
      Effect.timeoutOption(MIRROR_TIMEOUT),
      Effect.tap((answer) =>
        Option.isSome(answer)
          ? Effect.void
          : Effect.logWarning("ortresd did not take an agent's tool session in time", {
              action,
              threadId,
            }),
      ),
      Effect.catchCause((cause) => {
        if (Cause.hasInterruptsOnly(cause)) return Effect.interrupt;
        // The cause of a payload that does not fit can quote it, and it can hold a token.
        return (
          isLost(Cause.squash(cause))
            ? Effect.void
            : Effect.logWarning("ortresd failed an agent's tool session", { action, threadId })
        ).pipe(Effect.as(Option.none<A>()));
      }),
    );
  });

  const mirroredMcpSessions = McpProviderSessions.McpProviderSessions.of({
    ...mcpSessions,
    set: Effect.fn("OrtresdAcpSessions.setMcpSession")(function* (config) {
      yield* mcpSessions.set(config);
      yield* mirror(
        config.threadId,
        "setMcpSession",
        client["internal.acpRegistry.setMcpSession"](wireMcpSession(config)),
      );
    }),
    clear: Effect.fn("OrtresdAcpSessions.clearMcpSession")(function* (threadId) {
      yield* mcpSessions.clear(threadId);
      yield* mirror(
        threadId,
        "clearMcpSession",
        client["internal.acpRegistry.clearMcpSession"]({ threadId }),
      );
    }),
    recordHtmlRender: Effect.fn("OrtresdAcpSessions.recordHtmlRender")(
      function* (threadId, input, reference) {
        yield* mcpSessions.recordHtmlRender(threadId, input, reference);
        yield* mirror(
          threadId,
          "recordHtmlRender",
          Effect.suspend(() =>
            client["internal.acpRegistry.recordHtmlRender"]({
              threadId,
              html: input.html.toWellFormed(),
              ...(input.path === undefined ? {} : { path: input.path.toWellFormed() }),
              title: input.title.toWellFormed(),
              height: input.height,
              reference: { ...reference, title: reference.title.toWellFormed() },
            }),
          ),
        );
      },
    ),
    takeHtmlRender: Effect.fn("OrtresdAcpSessions.takeHtmlRender")(
      function* (threadId, input, reported) {
        const taken = yield* mcpSessions.takeHtmlRender(threadId, input, reported);
        if (reported !== undefined) {
          yield* mirror(
            threadId,
            "takeHtmlRender",
            client["internal.acpRegistry.takeHtmlRender"]({
              threadId,
              reference: { ...reported, title: reported.title.toWellFormed() },
            }),
          );
        }
        return taken;
      },
    ),
    toolResultEpoch: Effect.fn("OrtresdAcpSessions.toolResultEpoch")(function* (threadId) {
      if (Option.isNone(yield* linkOf(threadId))) {
        return yield* mcpSessions.toolResultEpoch(threadId);
      }
      const epoch = yield* mirror(
        threadId,
        "toolResultEpoch",
        client["internal.acpRegistry.toolResultEpoch"]({ threadId }),
      );
      // No turn has this epoch, so the result is dropped rather than shown on a later turn.
      return Option.getOrElse(epoch, () => Number.MAX_SAFE_INTEGER);
    }),
    recordToolResult: Effect.fn("OrtresdAcpSessions.recordToolResult")(
      function* (threadId, toolName, input, output, options) {
        yield* mcpSessions.recordToolResult(threadId, toolName, input, output, options);
        yield* mirror(
          threadId,
          "recordToolResult",
          Effect.suspend(() =>
            client["internal.acpRegistry.recordToolResult"]({
              threadId,
              toolName,
              input: wireJson(input),
              output: wireJson(output),
              ...(options?.providerSessionId === undefined
                ? {}
                : { providerSessionId: options.providerSessionId }),
              ...(options?.epoch === undefined ? {} : { epoch: options.epoch }),
            }),
          ),
        );
      },
    ),
  });

  const servicesFor = Effect.fnUntraced(function* (selfInvocation: SelfInvocation) {
    const services: Services = {
      catalog: yield* AcpRegistrySupport.AcpRegistryCatalog,
      loggers: yield* ProviderEventLoggers.ProviderEventLoggers,
      paths: (yield* ProviderHost.ProviderHost).paths,
      selfInvocation,
      coordinator: Option.getOrUndefined(
        yield* Effect.serviceOption(AcpRegistryRuntimeCoordinator.AcpRegistryRuntimeCoordinator),
      ),
      continuations: yield* ProviderContinuationRequests.ProviderContinuationRequests,
    };
    return services;
  });

  const signIn: NonNullable<AcpRegistrySessionHost["Service"]["signIn"]> = Effect.fn(
    "OrtresdAcpSessions.signIn",
  )(function* ({ instanceId, settings, environment, selfInvocation }) {
    const services = yield* servicesFor(selfInvocation);
    const failed = (detail: string) =>
      new ProviderSetupError({ instanceId, operation: "start", detail });
    /** What ortresd answered, or a text that holds nothing of the request. */
    const setupError = (cause: Cause.Cause<unknown>) => {
      const error = Cause.squash(cause);
      if (isSetupError(error)) return error;
      return failed(
        isLost(error)
          ? "The connection to ortresd, which ran this sign-in, ended."
          : "Sign-in failed. Start again.",
      );
    };
    const answered = <A, E, R>(effect: Effect.Effect<A, E, R>) =>
      effect.pipe(
        Effect.catchCause((cause) =>
          Cause.hasInterruptsOnly(cause)
            ? Effect.failCause(cause as Cause.Cause<never>)
            : Effect.fail(setupError(cause)),
        ),
      );

    return (methodId, context) =>
      Effect.gen(function* () {
        const link = yield* linked(services);
        if (Option.isNone(link)) return false;
        const signInId = context.flowId;
        yield* Effect.acquireUseRelease(
          Effect.tap(Scope.fork(scope), (made) =>
            Effect.sync(() => signInScopes.set(signInId, made)),
          ),
          () =>
            answered(
              untilLost(
                link.value,
                client["internal.acpRegistry.signIn"]({
                  signInId,
                  instanceId,
                  settings,
                  cwd: services.paths.cwd,
                  environment: wireEnvironment(environment),
                  methodId,
                }).pipe(
                  Stream.runForEach((step) =>
                    step._tag === "Verifying"
                      ? context.verifying
                      : context.setInteraction(step.interaction, (response) =>
                          answered(
                            untilLost(
                              link.value,
                              client["internal.acpRegistry.signInRespond"]({
                                signInId,
                                interactionId: step.interaction.id,
                                response,
                              }),
                            ),
                          ).pipe(Effect.asVoid),
                        ),
                  ),
                ),
              ),
            ),
          // The end of this flow lets a sign-out or the next sign-in start, so the agent goes first.
          (made) =>
            settle(
              link.value,
              "signInStop",
              client["internal.acpRegistry.signInStop"]({ signInId }).pipe(
                Effect.timeout(CLOSE_TIMEOUT),
              ),
            ).pipe(
              Effect.andThen(Effect.sync(() => signInScopes.delete(signInId))),
              Effect.andThen(Scope.close(made, Exit.void)),
            ),
        );
        return true;
      });
  });

  const host: AcpRegistrySessionHost["Service"]["host"] = Effect.fn("OrtresdAcpSessions.host")(
    function* ({ adapter, instance, hostEnvironment, selfInvocation, startupKey }) {
      const { driver } = adapter;
      const services = yield* servicesFor(selfInvocation);
      const wireInstance = wireJson({
        ...instance,
        // This server's environment can differ from ortresd's: a login shell adds to PATH here.
        environment: [
          ...Object.entries(hostEnvironment).flatMap(([name, value]) =>
            value === undefined || SIDECAR_VARIABLES.has(name)
              ? []
              : [{ name, value, sensitive: true }],
          ),
          ...instance.environment,
        ],
      });

      const openHosted = Effect.fn("OrtresdAcpSessions.openSession")(function* (
        link: Link,
        openInput: ProviderAdapter.ProviderAdapterV2OpenSessionInput,
      ) {
        const { promptSuggestions: _, ...input } = openInput;
        const { providerSessionId, threadId } = input;
        const sessionId = { providerSessionId };

        const call = <A, E>(
          send: Effect.Effect<A, E>,
          failed: (cause: unknown) => ProviderAdapter.ProviderAdapterV2Error,
        ): Effect.Effect<A, ProviderAdapter.ProviderAdapterV2Error> =>
          untilLost(link, send).pipe(
            Effect.catchCause((cause) => {
              if (Cause.hasInterruptsOnly(cause)) return Effect.interrupt;
              const error = Cause.squash(cause);
              return Effect.fail(isAdapterError(error) ? error : failed(error));
            }),
          );
        const withInput = (value: unknown) => ({ ...sessionId, input: wireJson(value) });

        /** Gives ortresd what the agent of `id` needs to reach this server's MCP tools. */
        const hostThread = Effect.fnUntraced(function* (id: ThreadId) {
          hosted.set(id, { owner: providerSessionId, instanceId: adapter.instanceId });
          const config = yield* mcpSessions.read(id);
          if (config !== undefined) yield* mirroredMcpSessions.set(config);
        });

        yield* Effect.addFinalizer(() =>
          Effect.gen(function* () {
            yield* settle(
              link,
              "closeSession",
              client["internal.acpRegistry.closeSession"](sessionId).pipe(
                Effect.timeout(CLOSE_TIMEOUT),
              ),
            );
            for (const [id, session] of hosted) {
              if (session.owner !== providerSessionId) continue;
              yield* mirror(
                id,
                "clearMcpSession",
                client["internal.acpRegistry.clearMcpSession"]({ threadId: id }),
              );
              if (hosted.get(id) === session) hosted.delete(id);
            }
            for (const [id, thread] of continuationThreads) {
              if (hosted.has(thread)) continue;
              continuationThreads.delete(id);
              yield* settle(
                link,
                "releaseContinuation",
                client["internal.acpRegistry.releaseContinuation"]({ id }),
              );
            }
            if (hosted.size > 0) return;
            const ended = resolvedAgents;
            resolvedAgents = yield* Scope.fork(scope);
            yield* Scope.close(ended, Exit.void);
          }),
        );
        yield* hostThread(threadId);

        const openFailed = (cause: unknown) =>
          new ProviderAdapter.ProviderAdapterOpenSessionError({ driver, providerSessionId, cause });
        const opening = call(
          client["internal.acpRegistry.openSession"]({
            instance: wireInstance,
            input: wireJson(input),
          }),
          openFailed,
        );
        const opened = yield* services.coordinator === undefined
          ? opening
          : services.coordinator.withForegroundStartup(startupKey, opening);

        let { providerSession, sharedProcessKey } = opened;
        /** A thread or a turn can restart the agent, in another process and with other abilities. */
        const refresh = settle(
          link,
          "readSession",
          client["internal.acpRegistry.readSession"](sessionId).pipe(
            Effect.map((read) => {
              ({ providerSession, sharedProcessKey } = read);
            }),
          ),
        );

        const events = client["internal.acpRegistry.events"](sessionId).pipe(
          Stream.tap((event) =>
            Effect.sync(() => {
              if (event.type === "provider_session.updated") {
                providerSession = event.providerSession;
              }
            }),
          ),
          // As in this process, the events of a session end only when it fails.
          Stream.concat(Stream.never),
          Stream.interruptWhen(Deferred.await(link.lost)),
          Stream.mapError((cause) =>
            isAdapterError(cause)
              ? cause
              : new ProviderAdapter.ProviderAdapterEventStreamError({
                  driver,
                  providerSessionId,
                  cause,
                }),
          ),
        );

        const startFailed =
          (turn: ProviderAdapter.ProviderAdapterV2TurnInput) => (cause: unknown) =>
            new ProviderAdapter.ProviderAdapterTurnStartError({
              driver,
              threadId: turn.threadId,
              providerThreadId: turn.providerThread.id,
              runId: turn.runId,
              cause,
            });

        const session: ProviderAdapter.ProviderAdapterV2SessionRuntime = {
          instanceId: adapter.instanceId,
          driver,
          providerSessionId,
          get providerSession() {
            return providerSession;
          },
          ...(opened.canResumeAfterRestart === null
            ? {}
            : { canResumeAfterRestart: opened.canResumeAfterRestart }),
          ...(opened.backgroundTasksEndWithProcess === true
            ? { backgroundTasksEndWithProcess: true as const }
            : {}),
          events,
          ...(opened.hasPendingBackgroundWork
            ? {
                hasPendingBackgroundWork: call(
                  client["internal.acpRegistry.hasPendingBackgroundWork"](sessionId),
                  openFailed,
                ).pipe(
                  Effect.map((pending) => pending === true),
                  // Without its session the agent has nothing left to report.
                  Effect.orElseSucceed(() => false),
                ),
              }
            : {}),
          ensureThread: Effect.fn("OrtresdAcpSessions.ensureThread")(function* (threadInput) {
            yield* hostThread(threadInput.threadId);
            const thread = yield* call(
              client["internal.acpRegistry.ensureThread"](withInput(threadInput)),
              (cause) =>
                new ProviderAdapter.ProviderAdapterEnsureThreadError({
                  driver,
                  threadId: threadInput.threadId,
                  cause,
                }),
            );
            yield* refresh;
            return thread;
          }),
          resumeThread: Effect.fn("OrtresdAcpSessions.resumeThread")(function* (threadInput) {
            if (threadInput.threadId !== undefined) yield* hostThread(threadInput.threadId);
            const thread = yield* call(
              client["internal.acpRegistry.resumeThread"](withInput(threadInput)),
              (cause) =>
                new ProviderAdapter.ProviderAdapterResumeThreadError({
                  driver,
                  providerSessionId,
                  providerThreadId: threadInput.providerThread.id,
                  cause,
                }),
            );
            yield* refresh;
            return thread;
          }),
          startTurn: Effect.fn("OrtresdAcpSessions.startTurn")(function* (turn) {
            yield* call(
              client["internal.acpRegistry.startTurn"](withInput(turn)),
              startFailed(turn),
            );
            yield* refresh;
          }),
          compactThread: Effect.fn("OrtresdAcpSessions.compactThread")(function* (turn) {
            yield* call(
              client["internal.acpRegistry.compactThread"](withInput(turn)),
              startFailed(turn),
            );
            yield* refresh;
          }),
          steerTurn: (steer) =>
            call(
              client["internal.acpRegistry.steerTurn"](withInput(steer)),
              (cause) =>
                new ProviderAdapter.ProviderAdapterSteerRunError({
                  driver,
                  providerThreadId: steer.providerThread.id,
                  providerTurnId: steer.providerTurnId,
                  cause,
                }),
            ).pipe(Effect.asVoid),
          ...(opened.awaitsBackgroundTasks
            ? {
                awaitBackgroundTasks: (tasks) =>
                  call(
                    client["internal.acpRegistry.awaitBackgroundTasks"](withInput(tasks)),
                    (cause) =>
                      new ProviderAdapter.ProviderAdapterProtocolError({
                        driver,
                        detail: "Could not mark the background tasks to wait for",
                        cause,
                      }),
                  ).pipe(Effect.map((answer) => answer ?? { matched: [] })),
              }
            : {}),
          interruptTurn: (interrupt) =>
            call(
              client["internal.acpRegistry.interruptTurn"](withInput(interrupt)),
              (cause) =>
                new ProviderAdapter.ProviderAdapterInterruptError({
                  driver,
                  providerThreadId: interrupt.providerThread.id,
                  providerTurnId: interrupt.providerTurnId,
                  cause,
                }),
            ).pipe(Effect.asVoid),
          respondToRuntimeRequest: (response) =>
            call(
              client["internal.acpRegistry.respondToRuntimeRequest"](withInput(response)),
              (cause) =>
                new ProviderAdapter.ProviderAdapterRuntimeRequestResponseError({
                  driver,
                  requestId: response.requestId,
                  cause,
                }),
            ).pipe(Effect.asVoid),
          readThreadSnapshot: (read) =>
            call(
              client["internal.acpRegistry.readThreadSnapshot"](withInput(read)),
              (cause) =>
                new ProviderAdapter.ProviderAdapterReadThreadSnapshotError({
                  driver,
                  providerThreadId: read.providerThread.id,
                  cause,
                }),
            ),
          rollbackThread: (rollback) =>
            call(
              client["internal.acpRegistry.rollbackThread"](withInput(rollback)),
              (cause) =>
                new ProviderAdapter.ProviderAdapterRollbackThreadError({
                  driver,
                  providerThreadId: rollback.providerThread.id,
                  checkpointId: rollback.target.checkpointId,
                  cause,
                }),
            ),
          forkThread: Effect.fn("OrtresdAcpSessions.forkThread")(function* (fork) {
            yield* hostThread(fork.targetThreadId);
            return yield* call(
              client["internal.acpRegistry.forkThread"](withInput(fork)),
              (cause) =>
                new ProviderAdapter.ProviderAdapterForkThreadError({
                  driver,
                  providerThreadId: fork.sourceProviderThread.id,
                  cause,
                }),
            );
          }),
        };
        return Object.defineProperty(session, "sharedProcessKey", {
          enumerable: true,
          get: () => sharedProcessKey ?? undefined,
        });
      });

      return {
        ...adapter,
        openSession: Effect.fn("OrtresdAcpSessions.chooseSession")(function* (input) {
          const link = yield* linked(services);
          if (Option.isSome(link)) return yield* openHosted(link.value, input);
          if (lostAt !== undefined) {
            // Else the lost agent could still write to the native session this one resumes.
            const passed = (yield* Clock.currentTimeMillis) - lostAt;
            yield* Effect.sleep(Math.max(0, AGENTS_END_WITHIN_MILLIS - passed));
          }
          return yield* adapter.openSession(input);
        }),
      };
    },
  );

  return Layer.mergeAll(
    Layer.succeed(McpProviderSessions.McpProviderSessions, mirroredMcpSessions),
    Layer.succeed(AcpRegistrySessionHost, { host, signIn }),
  );
});

/** Needs a connection to ortresd and the store that `McpProviderSessions.layer` makes. */
export const layer = Layer.unwrap(make).pipe(Layer.provide(McpProviderSessions.layer));

/**
 * `McpProviderSessions.layer`, unless `ORTRES_RUST_ACP` is set and ortresd started this server.
 * Then the store also tells ortresd what its agents need of it, and the ACP Registry driver finds
 * an `AcpRegistrySessionHost` beside it.
 */
export const layerMcpProviderSessions = Layer.unwrap(
  Effect.gen(function* () {
    if (!(yield* enabled)) return McpProviderSessions.layer;
    if (Option.isNone(yield* OrtresdInternal.OrtresdInternalConfig)) {
      yield* Effect.logWarning(
        "ORTRES_RUST_ACP needs ortresd, which did not start this server, so this server runs ACP agents",
      );
      return McpProviderSessions.layer;
    }
    return layer.pipe(
      Layer.provide([OrtresdInternal.layerFromConfig, SqlitePersistence.layerConfig]),
    );
  }),
);
