import { ProviderSetupError, type ProviderInstanceId } from "@ortres/contracts";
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

const LINK_TIMEOUT = "10 seconds";
const RETRY_DELAY = "1 second";

interface Link {
  readonly registrationId: string;
  readonly lost: Deferred.Deferred<never, OrtresdLostError>;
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
    function* (options) {
      const { instanceId, settings, cwd } = options;
      const environment = wireEnvironment(options.environment);
      const catalog = yield* AcpRegistrySupport.AcpRegistryCatalog;
      const coordinator = Option.getOrUndefined(
        yield* Effect.serviceOption(AcpRegistryRuntimeCoordinator.AcpRegistryRuntimeCoordinator),
      );
      const agentKey = acpRegistryAgentKey(options);
      const credentialBinding = acpRegistryCredentialBinding(agentKey);
      const links = yield* SubscriptionRef.make<Link | undefined>(undefined);
      const lock = yield* Semaphore.make(1);
      /** The `Begin` that keeps sessions out. */
      let closedBy: number | undefined;
      const isChanging = () => closedBy !== undefined;
      const access = ProviderAuthFlow.makeSessionAccess({ instanceId, lock, isChanging });

      const serve = Effect.gen(function* () {
        const scope = yield* Effect.scope;
        const registrationId = yield* random.uuidV4().pipe(Effect.orDie);
        const link: Link = {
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
          SubscriptionRef.set(links, undefined).pipe(
            Effect.andThen(Deferred.fail(link.lost, new OrtresdLostError())),
          ),
        );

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
              return SubscriptionRef.set(links, link);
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
        }).pipe(Stream.runForEach(handle));
      });

      yield* Effect.scoped(serve).pipe(
        Effect.catchCause((cause) =>
          Cause.hasInterruptsOnly(cause) ? Effect.interrupt : Effect.void,
        ),
        // The cause is not logged: one of a payload that does not fit quotes it.
        Effect.andThen(Effect.logWarning("ortresd's sign-in of a provider ended", { instanceId })),
        Effect.andThen(Effect.sleep(RETRY_DELAY)),
        Effect.forever,
        Effect.forkScoped,
      );

      const linked = SubscriptionRef.changes(links).pipe(
        Stream.filter((link) => link !== undefined),
        Stream.runHead,
        Effect.timeoutOption(LINK_TIMEOUT),
        Effect.map(Option.flatten),
      );
      const call = <A, E>(
        operation: string,
        send: Effect.Effect<A, E>,
      ): Effect.Effect<A, ProviderSetupError> =>
        linked.pipe(
          Effect.flatMap(
            Option.match({
              onNone: () => Effect.fail(new OrtresdLostError()),
              onSome: ({ lost }) => Effect.raceFirst(send, Deferred.await(lost)),
            }),
          ),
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
        );
      /** For the link there is now: the next one starts afresh. */
      const tell = Effect.fn("OrtresdProviderAuth.tell")(
        function* (method: "invalidate" | "refreshMethods") {
          const link = yield* SubscriptionRef.get(links);
          if (link === undefined) return;
          const { registrationId } = link;
          yield* client[`internal.providerAuth.${method}`]({ registrationId }).pipe(
            Effect.raceFirst(Deferred.await(link.lost)),
          );
        },
        Effect.catchCause((cause) =>
          Cause.hasInterruptsOnly(cause) ? Effect.interrupt : Effect.void,
        ),
      );

      return {
        credentialBinding,
        runsElsewhere: true,
        isChangingCredentials: Effect.sync(isChanging),
        withAccess: access.withAccess,
        invalidate: lock
          .withPermit(Effect.suspend(() => (isChanging() ? Effect.void : access.stopOwnedSessions)))
          .pipe(Effect.andThen(tell("invalidate"))),
        refreshMethods: tell("refreshMethods"),
        start: (ownerSessionId, _stopSessions, methodId, returnUrl, callbackMode) =>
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
          ),
        respond: (ownerSessionId, input) =>
          call("respond", client["internal.providerAuth.respond"]({ ownerSessionId, input })),
        complete: (ownerSessionId, { flowId, callbackUrl }) =>
          call(
            "complete",
            client["internal.providerAuth.complete"]({
              ownerSessionId,
              input: { instanceId, flowId, callbackUrl },
            }),
          ),
        cancel: (ownerSessionId, flowId) =>
          call(
            "cancel",
            client["internal.providerAuth.cancel"]({
              ownerSessionId,
              input: { instanceId, flowId },
            }),
          ),
        logout: () =>
          call(
            "logout",
            client["internal.providerAuth.logout"]({ ownerSessionId: "", input: { instanceId } }),
          ),
        subscribe: (ownerSessionId) =>
          SubscriptionRef.changes(links).pipe(
            Stream.switchMap((link) =>
              link === undefined
                ? Stream.empty
                : client["internal.providerAuth.subscribe"]({
                    registrationId: link.registrationId,
                    ownerSessionId,
                  }).pipe(Stream.catchCause(() => Stream.empty)),
            ),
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
