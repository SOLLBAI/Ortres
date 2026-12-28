import {
  ProviderSetupError,
  type ProviderAuthState,
  type ProviderInstanceId,
} from "@ortres/contracts";
import {
  AcpRegistryAuthHost,
  acpRegistryAgentKey,
  acpRegistryCredentialBinding,
} from "@ortres/provider-acp-registry/server";
import * as AcpRegistryRuntimeCoordinator from "@ortres/provider-acp-registry/server/AcpRegistryRuntimeCoordinator";
import * as AcpRegistrySupport from "@ortres/provider-acp-registry/server/AcpRegistrySupport";
import type { ProviderAuthController } from "@ortres/provider-core/server/auth";
import * as ProviderAuthFlow from "@ortres/provider-core/server/providerAuthFlow";
import * as Cause from "effect/Cause";
import * as Context from "effect/Context";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Fiber from "effect/Fiber";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";
import * as Scope from "effect/Scope";
import * as Semaphore from "effect/Semaphore";
import * as Stream from "effect/Stream";
import * as SubscriptionRef from "effect/SubscriptionRef";
import * as SecureRandom from "effect/crypto/SecureRandom";

import { wireEnvironment, wireJson } from "./OrtresdAcpSessions.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";
import type { ProviderAuthAsk, ProviderAuthRefusal } from "./OrtresdProviderAuthRpcs.ts";

type Binding = ProviderAuthController["credentialBinding"];

/** What `ProviderAuthService`, which is built above the provider instances, does for a sign-in. */
interface SessionOwner {
  /** Runs `close` once no other change of the same credentials runs. */
  readonly admit: (
    instanceId: ProviderInstanceId,
    operation: "start" | "logout",
    binding: Binding,
    close: Effect.Effect<void>,
  ) => Effect.Effect<void, ProviderSetupError>;
  readonly stopSessions: (
    instanceId: ProviderInstanceId,
    binding: Binding,
  ) => Effect.Effect<void, ProviderSetupError>;
}

/** Here while ortresd keeps the sign-ins of the ACP agents, whose sessions this server runs. */
export class OrtresdProviderAuth extends Context.Service<
  OrtresdProviderAuth,
  { readonly attach: (owner: SessionOwner) => Effect.Effect<void> }
>()("ortres/ortresd/OrtresdProviderAuth") {}

const REGISTER_TIMEOUT = "10 seconds";

interface Link {
  readonly _tag: "Ortresd";
  readonly registrationId: string;
  readonly lost: Deferred.Deferred<never, OrtresdLostError>;
}

interface InProcess {
  readonly _tag: "InProcess";
  readonly auth: ProviderAuthController;
}

class OrtresdLostError extends Schema.TaggedError<OrtresdLostError>()(
  "OrtresdProviderAuthLostError",
  {},
) {}

type AskError = ProviderSetupError | AcpRegistrySupport.AcpRegistryError;

const isSetupError = Schema.is(ProviderSetupError);
const isRegistryError = Schema.is(AcpRegistrySupport.AcpRegistryError);

/** Holds nothing of a cause it does not know: that can quote a credential. */
const refusalOf = (cause: Cause.Cause<unknown>): ProviderAuthRefusal => {
  const error = Cause.squash(cause);
  if (isSetupError(error)) return { operation: error.operation, detail: error.detail };
  if (isRegistryError(error)) return { reason: error.reason, detail: error.detail };
  return { detail: "The server could not prepare the provider's sign-in. Try again." };
};

const make = Effect.gen(function* () {
  const client = yield* OrtresdInternal.OrtresdInternal;
  const random = yield* SecureRandom.SecureRandom;
  const owner = yield* Deferred.make<SessionOwner>();

  const makeAuth: AcpRegistryAuthHost["Service"]["make"] = Effect.fn("OrtresdProviderAuth.make")(
    function* (options, inProcess) {
      const { instanceId, settings, cwd } = options;
      const environment = wireEnvironment(options.environment);
      const catalog = yield* AcpRegistrySupport.AcpRegistryCatalog;
      const coordinator = Option.getOrUndefined(
        yield* Effect.serviceOption(AcpRegistryRuntimeCoordinator.AcpRegistryRuntimeCoordinator),
      );
      const agentKey = acpRegistryAgentKey(options);
      const credentialBinding = acpRegistryCredentialBinding(agentKey);
      /** Who keeps the sign-in; nobody yet while ortresd is asked to. */
      const keeper = yield* SubscriptionRef.make<Link | InProcess | undefined>(undefined);
      const lock = yield* Semaphore.make(1);
      /** The `Begin` that keeps sessions out. */
      let closedBy: number | undefined;
      const isChanging = () => closedBy !== undefined;
      const access = ProviderAuthFlow.makeSessionAccess({ instanceId, lock, isChanging });

      const serve = Effect.gen(function* () {
        const scope = yield* Effect.scope;
        const registrationId = yield* random.uuidV4().pipe(Effect.orDie);
        const link: Link = {
          _tag: "Ortresd",
          registrationId,
          lost: yield* Deferred.make<never, OrtresdLostError>(),
        };
        const asked = new Map<
          number,
          { readonly fiber: Fiber.Fiber<void>; readonly holds: boolean }
        >();
        /** What the catalog made for agents that may run, such as their temp folders. */
        let agents: Scope.Closeable | undefined;
        yield* Effect.addFinalizer(() =>
          SubscriptionRef.set(keeper, undefined).pipe(
            Effect.andThen(Deferred.fail(link.lost, new OrtresdLostError())),
          ),
        );

        const registered = yield* Deferred.make<void>();
        const answer = (id: number, value: unknown) =>
          client["internal.providerAuth.answer"]({
            registrationId,
            id,
            value: wireJson(value),
          }).pipe(Effect.orDie);
        const run = Effect.fnUntraced(function* (
          ask: { readonly id: number },
          holds: boolean,
          work: Effect.Effect<void, AskError>,
        ) {
          const fiber = yield* work.pipe(
            Effect.catchCause((cause) =>
              Cause.hasInterruptsOnly(cause)
                ? Effect.interrupt
                : client["internal.providerAuth.answer"]({
                    registrationId,
                    id: ask.id,
                    error: refusalOf(cause),
                  }).pipe(Effect.ignoreCause, Effect.asVoid),
            ),
            Effect.forkIn(scope),
          );
          asked.set(ask.id, { fiber, holds });
        });
        const once = <A>(ask: { readonly id: number }, work: Effect.Effect<A, AskError>) =>
          run(
            ask,
            false,
            Effect.flatMap(work, (value) => answer(ask.id, value)).pipe(Effect.asVoid),
          );
        const held = (id: number, value: unknown) =>
          Effect.andThen(answer(id, value), Effect.never);

        const handle = (ask: ProviderAuthAsk): Effect.Effect<void> => {
          switch (ask._tag) {
            case "Registered":
              return SubscriptionRef.set(keeper, link).pipe(
                Effect.andThen(Deferred.succeed(registered, undefined)),
              );
            case "Begin":
              return run(
                ask,
                true,
                Deferred.await(owner).pipe(
                  Effect.flatMap(({ admit }) =>
                    admit(
                      instanceId,
                      ask.operation,
                      credentialBinding,
                      // A session that is being admitted is stopped with the others afterwards.
                      lock.withPermit(
                        Effect.sync(() => {
                          closedBy = ask.id;
                        }),
                      ),
                    ),
                  ),
                  Effect.andThen(held(ask.id, null)),
                  Effect.ensuring(
                    Effect.sync(() => {
                      if (closedBy === ask.id) closedBy = undefined;
                    }),
                  ),
                ),
              );
            case "StopSessions":
              return once(
                ask,
                Deferred.await(owner).pipe(
                  Effect.flatMap(({ stopSessions }) => stopSessions(instanceId, credentialBinding)),
                  Effect.ensuring(access.stopOwnedSessions),
                ),
              );
            case "Changed":
              return once(ask, options.onChanged(ask.authenticated)).pipe(
                // The credentials did change, so this goes on when nobody waits for it.
                Effect.andThen(Effect.sync(() => asked.delete(ask.id))),
              );
            case "Inspect":
              return once(ask, catalog.inspect(settings, environment));
            case "Agent":
              return Effect.gen(function* () {
                const made = (agents ??= yield* Scope.fork(scope));
                yield* once(
                  ask,
                  catalog.resolve(settings, cwd, environment).pipe(Scope.provide(made)),
                );
              });
            case "Foreground":
              return run(
                ask,
                true,
                coordinator?.withForegroundStartup(agentKey, held(ask.id, null)) ??
                  held(ask.id, null),
              );
            case "Probe":
              return run(
                ask,
                true,
                coordinator === undefined
                  ? held(ask.id, true)
                  : coordinator
                      .runBackgroundProbe(agentKey, held(ask.id, true))
                      // A foreground startup takes the turn, or took it already.
                      .pipe(Effect.andThen(answer(ask.id, false)), Effect.asVoid),
              );
            case "Release":
              return Effect.gen(function* () {
                const released = asked.get(ask.id);
                if (released === undefined) return;
                asked.delete(ask.id);
                yield* Fiber.interrupt(released.fiber);
                if (agents === undefined || [...asked.values()].some(({ holds }) => holds)) return;
                const unused = agents;
                agents = undefined;
                yield* Scope.close(unused, Exit.void);
              });
          }
        };

        yield* client["internal.providerAuth.register"]({
          registrationId,
          instanceId,
          settings,
          cwd,
          environment,
        }).pipe(
          Stream.runForEach(handle),
          Effect.raceFirst(
            Deferred.await(registered).pipe(
              Effect.timeoutOrElse({
                duration: REGISTER_TIMEOUT,
                orElse: () => Effect.fail(new OrtresdLostError()),
              }),
              Effect.andThen(Effect.never),
            ),
          ),
        );
      });

      // One attempt: the user must be able to sign in without ortresd, and two keepers that take
      // turns could each hold a sign-in.
      yield* Effect.scoped(serve).pipe(
        Effect.catchCause((cause) =>
          Cause.hasInterruptsOnly(cause) ? Effect.interrupt : Effect.void,
        ),
        // The cause is not logged: one of a payload that does not fit quotes it.
        Effect.andThen(
          Effect.logWarning("ortresd does not keep the sign-in of a provider", { instanceId }),
        ),
        Effect.andThen(inProcess),
        Effect.flatMap((auth) => SubscriptionRef.set(keeper, { _tag: "InProcess", auth })),
        Effect.forkScoped,
      );

      const settled = Effect.gen(function* () {
        const first = yield* SubscriptionRef.changes(keeper).pipe(
          Stream.filter((current) => current !== undefined),
          Stream.runHead,
        );
        // The stream has no end.
        return Option.isSome(first) ? first.value : yield* Effect.never;
      });
      const controllerInProcess = Effect.map(SubscriptionRef.get(keeper), (current) =>
        current?._tag === "InProcess" ? current.auth : undefined,
      );
      const call = <E>(
        operation: string,
        send: Effect.Effect<ProviderAuthState, E>,
        here: (
          auth: ProviderAuthController,
        ) => Effect.Effect<ProviderAuthState, ProviderSetupError>,
      ): Effect.Effect<ProviderAuthState, ProviderSetupError> =>
        Effect.flatMap(settled, (current) =>
          current._tag === "InProcess"
            ? here(current.auth)
            : send.pipe(
                Effect.raceFirst(Deferred.await(current.lost)),
                Effect.catchCause((cause) => {
                  if (Cause.hasInterruptsOnly(cause)) return Effect.interrupt;
                  const error = Cause.squash(cause);
                  return Effect.fail(
                    isSetupError(error)
                      ? error
                      : new ProviderSetupError({
                          instanceId,
                          operation,
                          detail: "Could not reach the provider's sign-in. Try again.",
                        }),
                  );
                }),
              ),
        );
      /** Nothing while nobody keeps the sign-in: the next keeper starts afresh. */
      const tell = Effect.fn("OrtresdProviderAuth.tell")(
        function* (method: "invalidate" | "refreshMethods") {
          const current = yield* SubscriptionRef.get(keeper);
          if (current === undefined) return;
          if (current._tag === "InProcess") return yield* current.auth[method] ?? Effect.void;
          const { registrationId } = current;
          yield* client[`internal.providerAuth.${method}`]({ registrationId }).pipe(
            Effect.raceFirst(Deferred.await(current.lost)),
          );
        },
        Effect.catchCause((cause) =>
          Cause.hasInterruptsOnly(cause) ? Effect.interrupt : Effect.void,
        ),
      );
      /** Also those admitted before this process kept the sign-in. */
      const stopAll = (stopSessions: Effect.Effect<void, ProviderSetupError> = Effect.void) =>
        stopSessions.pipe(Effect.ensuring(access.stopOwnedSessions));

      return {
        credentialBinding,
        runsElsewhere: Effect.map(settled, ({ _tag }) => _tag === "Ortresd"),
        isChangingCredentials: Effect.flatMap(controllerInProcess, (auth) =>
          isChanging()
            ? Effect.succeed(true)
            : (auth?.isChangingCredentials ?? Effect.succeed(false)),
        ),
        withAccess: (task) =>
          access.withAccess(
            Effect.flatMap(controllerInProcess, (auth) => auth?.withAccess?.(task) ?? task),
          ),
        invalidate: lock
          .withPermit(Effect.suspend(() => (isChanging() ? Effect.void : access.stopOwnedSessions)))
          .pipe(Effect.andThen(tell("invalidate"))),
        refreshMethods: tell("refreshMethods"),
        start: (ownerSessionId, stopSessions, methodId, returnUrl, callbackMode) =>
          call(
            "start",
            client["internal.providerAuth.start"]({
              ownerSessionId,
              input: {
                instanceId,
                ...(methodId === undefined ? {} : { methodId }),
                ...(returnUrl === undefined ? {} : { returnUrl }),
                ...(callbackMode === undefined ? {} : { callbackMode }),
              },
            }),
            (auth) =>
              auth.start(ownerSessionId, stopAll(stopSessions), methodId, returnUrl, callbackMode),
          ),
        respond: (ownerSessionId, input) =>
          call(
            "respond",
            client["internal.providerAuth.respond"]({ ownerSessionId, input }),
            (auth) => auth.respond!(ownerSessionId, input),
          ),
        complete: (ownerSessionId, request) =>
          call(
            "complete",
            client["internal.providerAuth.complete"]({
              ownerSessionId,
              input: { instanceId, flowId: request.flowId, callbackUrl: request.callbackUrl },
            }),
            (auth) => auth.complete(ownerSessionId, request),
          ),
        cancel: (ownerSessionId, flowId) =>
          call(
            "cancel",
            client["internal.providerAuth.cancel"]({
              ownerSessionId,
              input: { instanceId, flowId },
            }),
            (auth) => auth.cancel(ownerSessionId, flowId),
          ),
        logout: (stopSessions) =>
          call(
            "logout",
            client["internal.providerAuth.logout"]({ ownerSessionId: "", input: { instanceId } }),
            (auth) => auth.logout(stopAll(stopSessions)),
          ),
        subscribe: (ownerSessionId) =>
          SubscriptionRef.changes(keeper).pipe(
            Stream.switchMap((current) => {
              if (current === undefined) return Stream.empty;
              if (current._tag === "InProcess") return current.auth.subscribe(ownerSessionId);
              const { registrationId } = current;
              return client["internal.providerAuth.subscribe"]({
                registrationId,
                ownerSessionId,
              }).pipe(Stream.catchCause(() => Stream.empty));
            }),
          ),
      } satisfies ProviderAuthController;
    },
  );

  return Context.make(AcpRegistryAuthHost, { make: makeAuth }).pipe(
    Context.add(OrtresdProviderAuth, {
      attach: (sessions) => Deferred.succeed(owner, sessions).pipe(Effect.asVoid),
    }),
  );
});

export const layer = Layer.effectContext(make);

/** `layer` when ortresd started this server; nothing otherwise. */
export const layerFromEnvironment = Layer.unwrap(
  Effect.map(
    OrtresdInternal.OrtresdInternalConfig,
    Option.match({
      onNone: () => Layer.empty,
      onSome: () => layer.pipe(Layer.provide(OrtresdInternal.layerFromConfig)),
    }),
  ),
);
