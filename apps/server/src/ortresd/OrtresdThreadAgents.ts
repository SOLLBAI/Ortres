import type { ProviderInstanceId } from "@ortres/contracts";
import * as AcpRegistryRuntimeCoordinator from "@ortres/provider-acp-registry/server/AcpRegistryRuntimeCoordinator";
import * as AcpRegistrySupport from "@ortres/provider-acp-registry/server/AcpRegistrySupport";
import * as ProviderEventLoggers from "@ortres/provider-core/server/ProviderEventLoggers";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as FiberMap from "effect/FiberMap";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";
import * as Scope from "effect/Scope";

import { wireJson } from "./OrtresdAcpSessions.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";

/** What this server does for the ACP agents of the threads that ortresd runs (node_agents.rs). */
interface Agents {
  readonly resolve: (
    input: typeof OrtresdInternal.OrchestrationAgentResolve.Type,
  ) => Effect.Effect<unknown>;
  readonly tell: (event: OrtresdInternal.OrchestrationAgentEvent) => Effect.Effect<void>;
}

const decodeResolve = Schema.decodeUnknownEffect(OrtresdInternal.OrchestrationAgentResolve);
const decodeEvents = Schema.decodeUnknownEffect(
  Schema.Struct({ events: Schema.Array(Schema.Unknown) }),
);
const decodeEvent = Schema.decodeUnknownEffect(OrtresdInternal.OrchestrationAgentEvent);

/**
 * The agents' catalog is built above `layerVcs`, where ortresd's requests are served. `layerVcs`
 * provides this service empty and `layerRegister`, next to the runtime, fills it.
 */
export class OrtresdThreadAgents extends Context.Service<
  OrtresdThreadAgents,
  {
    readonly register: (agents: Agents) => Effect.Effect<void>;
    /** Dies while nothing is registered. */
    readonly agents: Effect.Effect<Agents>;
  }
>()("ortres/ortresd/OrtresdThreadAgents") {}

export const layer = Layer.sync(OrtresdThreadAgents, () => {
  let registered: Agents | null = null;
  return {
    register: Effect.fn("OrtresdThreadAgents.register")(function* (agents: Agents) {
      yield* Effect.sync(() => {
        registered = agents;
      });
    }),
    agents: Effect.suspend(() =>
      registered === null
        ? Effect.die("The agents are not registered yet")
        : Effect.succeed(registered),
    ),
  };
});

const make = Effect.gen(function* () {
  const catalog = yield* AcpRegistrySupport.AcpRegistryCatalog;
  const loggers = yield* ProviderEventLoggers.ProviderEventLoggers;
  const coordinator = yield* AcpRegistryRuntimeCoordinator.AcpRegistryRuntimeCoordinator;
  const ortresd = yield* OrtresdInternal.OrtresdThreadCalls;
  // Holds what `resolve` makes for agents that run, such as their temp folders.
  const scope = yield* Effect.scope;
  const signIns = yield* FiberMap.make<ProviderInstanceId>();

  const signIn = Effect.fn("OrtresdThreadAgents.signIn")(
    function* (
      instanceId: ProviderInstanceId,
      action: Parameters<typeof coordinator.requestUrlAuthentication>[1],
    ) {
      if (!(yield* coordinator.requestUrlAuthentication(instanceId, action))) return;
      const { elicitationId } = action;
      yield* ortresd["internal.orchestration.acceptUrlAuthentication"]({
        instanceId,
        elicitationId,
      });
    },
    Effect.catchCause((cause) =>
      Effect.logWarning("ortresd did not learn that a sign-in page was accepted", { cause }),
    ),
  );

  return {
    resolve: ({ cwd, environment, settings }) =>
      catalog.resolve(settings, cwd, environment).pipe(
        Scope.provide(scope),
        Effect.match({
          onSuccess: (agent) => ({ agent: wireJson(agent) }),
          onFailure: ({ detail, reason }) => ({ error: { reason, detail } }),
        }),
      ),
    tell: (event) => {
      switch (event._tag) {
        case "NativeEvent":
          return loggers.native?.write(event.event, event.threadId) ?? Effect.void;
        case "AvailableCommands":
          return coordinator.publishAvailableCommands(event.instanceId, event.commands);
        case "LiveConfiguration":
          return coordinator.publishLiveConfiguration(event.instanceId, event.configuration);
        case "UrlAuthAction":
          return event.action === null
            ? FiberMap.remove(signIns, event.instanceId)
            : Effect.asVoid(
                FiberMap.run(signIns, event.instanceId, signIn(event.instanceId, event.action)),
              );
      }
    },
  } satisfies Agents;
});

export const layerRegister = Layer.unwrap(
  Effect.map(
    OrtresdInternal.OrtresdInternalConfig,
    Option.match({
      onNone: () => Layer.empty,
      onSome: () =>
        Layer.effectDiscard(
          Effect.gen(function* () {
            const registered = yield* OrtresdThreadAgents;
            yield* registered.register(yield* make);
          }),
        ).pipe(Layer.provide(OrtresdInternal.layerFromConfig)),
    }),
  ),
);

export const makeHandlers = Effect.gen(function* () {
  const registered = yield* OrtresdThreadAgents;
  return {
    orchestrationAgentResolve: Effect.fn("OrtresdThreadAgents.resolve")(function* (
      payload: unknown,
    ) {
      const input = yield* decodeResolve(payload).pipe(Effect.orDie);
      const { resolve } = yield* registered.agents;
      return yield* resolve(input);
    }),
    orchestrationAgentEvents: Effect.fn("OrtresdThreadAgents.events")(function* (payload: unknown) {
      const { events } = yield* decodeEvents(payload).pipe(Effect.orDie);
      const { tell } = yield* registered.agents;
      for (const event of events) {
        // One that cannot be read must not hide those after it.
        yield* decodeEvent(event).pipe(
          Effect.flatMap(tell),
          Effect.catchCause((cause) =>
            Effect.logWarning("Could not take what an agent of ortresd told", { cause }),
          ),
        );
      }
      return null;
    }),
  };
});
