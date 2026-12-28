import { InferenceServerId, ProviderInstanceId, ThreadId } from "@ortres/contracts";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Schema from "effect/Schema";

import * as InferenceServerRegistry from "../inference/InferenceServerRegistry.ts";
import * as McpInvocationContext from "../mcp/McpInvocationContext.ts";
import * as McpSessionRegistry from "../mcp/McpSessionRegistry.ts";
import * as Settings from "../serverSettings.ts";

type Registry = McpSessionRegistry.McpSessionRegistryShape;

/**
 * The credential registry is built above `layerVcs`, where ortresd's requests are served.
 * `layerVcs` provides this service empty and `layerRegister`, next to the runtime, fills it.
 */
export class OrtresdThreadCredentials extends Context.Service<
  OrtresdThreadCredentials,
  {
    readonly register: (registry: Registry) => Effect.Effect<void>;
    /** Dies while nothing is registered. */
    readonly registry: Effect.Effect<Registry>;
  }
>()("ortres/ortresd/OrtresdThreadCredentials") {}

export const layer = Layer.sync(OrtresdThreadCredentials, () => {
  let registered: Registry | null = null;
  return {
    register: Effect.fn("OrtresdThreadCredentials.register")(function* (registry: Registry) {
      yield* Effect.sync(() => {
        registered = registry;
      });
    }),
    registry: Effect.suspend(() =>
      registered === null
        ? Effect.die("The thread credentials are not registered yet")
        : Effect.succeed(registered),
    ),
  };
});

export const layerRegister = Layer.effectDiscard(
  Effect.gen(function* () {
    const credentials = yield* OrtresdThreadCredentials;
    yield* credentials.register(yield* McpSessionRegistry.McpSessionRegistry);
  }),
);

const decodeRequest = Schema.decodeUnknownEffect(
  Schema.Union([
    Schema.Struct({
      op: Schema.Literal("issue"),
      threadId: ThreadId,
      providerInstanceId: ProviderInstanceId,
      browserToolsAvailable: Schema.Boolean,
      capabilities: Schema.Array(Schema.Literals(McpInvocationContext.ALL_MCP_CAPABILITIES)),
      subagent: Schema.Boolean,
      inferenceServerId: Schema.NullOr(InferenceServerId),
    }),
    Schema.Struct({ op: Schema.Literal("resolve"), token: Schema.String }),
    Schema.Struct({ op: Schema.Literal("resolveInference"), token: Schema.String }),
    Schema.Struct({ op: Schema.Literal("touch"), threadId: ThreadId }),
    Schema.Struct({ op: Schema.Literal("revokeThread"), threadId: ThreadId }),
    Schema.Struct({
      op: Schema.Literal("revokeProviderSession"),
      providerSessionId: Schema.String,
    }),
  ]),
);

/**
 * The credentials of the threads ortresd runs. They stay here, because this server answers `/mcp`
 * and the inference gateway. ortresd names a linked inference server; its key never leaves here.
 */
export const makeHandlers = Effect.gen(function* () {
  const credentials = yield* OrtresdThreadCredentials;
  const settings = yield* Settings.ServerSettingsService;
  const linkedServer = (id: InferenceServerId) =>
    settings.getSettings.pipe(
      Effect.map(({ inferenceServers }) => inferenceServers[id]),
      Effect.orDie,
    );
  return {
    orchestrationCredentials: Effect.fn("OrtresdThreadCredentials.orchestrationCredentials")(
      function* (payload: unknown) {
        const request = yield* decodeRequest(payload).pipe(Effect.orDie);
        const registry = yield* credentials.registry;
        switch (request.op) {
          case "issue": {
            const id = request.inferenceServerId;
            const server = id === null ? undefined : yield* linkedServer(id);
            const { config } = yield* registry.issue({
              threadId: request.threadId,
              providerInstanceId: request.providerInstanceId,
              browserToolsAvailable: request.browserToolsAvailable,
              capabilities: new Set(request.capabilities),
              subagent: request.subagent,
              // Turned off since ortresd looked: no credential for it, as if it were not linked.
              ...(id !== null && server?.enabled === true
                ? { inferenceServer: { id, config: server } }
                : {}),
            });
            return {
              environmentId: config.environmentId,
              threadId: config.threadId,
              providerSessionId: config.providerSessionId,
              providerInstanceId: config.providerInstanceId,
              endpoint: config.endpoint,
              authorizationHeader: config.authorizationHeader,
              browserToolsAvailable: config.browserToolsAvailable,
              capabilities: [...(config.capabilities ?? [])],
              inferenceGateway: config.inferenceGateway ?? null,
            };
          }
          case "resolve": {
            const scope = yield* registry.resolve(request.token);
            if (scope?.thread === undefined) return null;
            return {
              threadId: scope.thread.threadId,
              providerInstanceId: scope.thread.providerInstanceId,
              subagent: scope.thread.subagent === true,
              capabilities: [...scope.capabilities],
            };
          }
          case "resolveInference": {
            const caller = yield* registry.resolveInference(request.token);
            if (caller === undefined) return null;
            const server = yield* linkedServer(caller.serverId);
            // Compared here, because a changed key would not show in what ortresd is given.
            return {
              serverId: caller.serverId,
              routesToServer:
                server !== undefined && InferenceServerRegistry.routesAlike(caller.pinned, server),
            };
          }
          case "touch":
            yield* registry.touch(request.threadId);
            return null;
          case "revokeThread":
            yield* registry.revokeThread(request.threadId);
            return null;
          case "revokeProviderSession":
            yield* registry.revokeProviderSession(request.providerSessionId);
            return null;
        }
      },
    ),
  };
});
