import { ProviderInstanceId, ProviderUsageLimitsUpdate } from "@ortres/contracts";
import type { ProviderInstance } from "@ortres/provider-core/server/driver";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Schema from "effect/Schema";

import { runClaudeHistoryOperation } from "../claudeHistoryWorker.ts";
import { claudeHistoryWorkerHost } from "../orchestration-v2/Adapters/ClaudeAdapterV2.ts";
import * as ProviderInstanceRegistry from "../provider/ProviderInstanceRegistry.ts";
import { wireJson } from "./OrtresdAcpSessions.ts";

type ClaudeInstance = Pick<ProviderInstance, "claudeSessions"> & {
  readonly snapshot: Pick<ProviderInstance["snapshot"], "applyUsageLimits">;
};

interface ClaudeInstancesHost {
  readonly instance: (instanceId: ProviderInstanceId) => Effect.Effect<ClaudeInstance | undefined>;
  readonly worker: Effect.Effect<Effect.Success<typeof claudeHistoryWorkerHost>>;
}

/**
 * What ortresd's Claude adapter asks of the instances this server owns, so that nothing is probed
 * or signed in twice. `layerVcs` provides it empty and `layerRegister`, next to the runtime,
 * fills it.
 */
export class OrtresdClaudeInstances extends Context.Service<
  OrtresdClaudeInstances,
  {
    readonly register: (host: ClaudeInstancesHost) => Effect.Effect<void>;
    /** Dies while nothing is registered. */
    readonly host: Effect.Effect<ClaudeInstancesHost>;
  }
>()("ortres/ortresd/OrtresdClaudeInstances") {}

export const layer = Layer.sync(OrtresdClaudeInstances, () => {
  let registered: ClaudeInstancesHost | null = null;
  return {
    register: Effect.fn("OrtresdClaudeInstances.register")(function* (host: ClaudeInstancesHost) {
      yield* Effect.sync(() => {
        registered = host;
      });
    }),
    host: Effect.suspend(() =>
      registered === null
        ? Effect.die("No Claude instances are registered yet")
        : Effect.succeed(registered),
    ),
  };
});

export const layerRegister = Layer.effectDiscard(
  Effect.gen(function* () {
    const registry = yield* OrtresdClaudeInstances;
    const instances = yield* ProviderInstanceRegistry.ProviderInstanceRegistry;
    const worker = yield* claudeHistoryWorkerHost;
    yield* registry.register({
      instance: instances.getInstance,
      worker: Effect.succeed(worker),
    });
  }),
);

const decodeRequest = Schema.decodeUnknownEffect(
  Schema.Union([
    Schema.Struct({ op: Schema.Literal("catalog"), providerInstanceId: ProviderInstanceId }),
    Schema.Struct({ op: Schema.Literal("worker") }),
    Schema.Struct({
      op: Schema.Literal("started"),
      providerInstanceId: ProviderInstanceId,
      cwd: Schema.String,
    }),
    Schema.Struct({
      op: Schema.Literal("usageLimits"),
      providerInstanceId: ProviderInstanceId,
      report: Schema.Struct({
        ...ProviderUsageLimitsUpdate.fields,
        checkedAt: Schema.String,
        authLabel: Schema.optionalKey(Schema.String),
        complete: Schema.optionalKey(Schema.Boolean),
      }),
    }),
    // ortresd asks this only for sessions under this server's own config folder.
    Schema.Struct({
      op: Schema.Literal("history"),
      method: Schema.Literals(["forkSession", "getSubagentMessages", "resolveSettings"]),
      sessionId: Schema.String,
      /** JSON, as the worker takes it. */
      options: Schema.String,
    }),
  ]),
);
const decodeModelsRequest = Schema.decodeUnknownEffect(
  Schema.Struct({ providerInstanceId: ProviderInstanceId, cwd: Schema.NullOr(Schema.String) }),
);

/** ortresd only reads who launched a subagent and its model; a transcript can be megabytes. */
const subagentMessage = (message: {
  readonly type: string;
  readonly parent_tool_use_id?: string | null;
  readonly message?: unknown;
}) => ({
  type: message.type,
  parent_tool_use_id: message.parent_tool_use_id,
  message: { model: (message.message as { readonly model?: unknown } | undefined)?.model },
});

export const makeHandlers = Effect.gen(function* () {
  const registry = yield* OrtresdClaudeInstances;
  const instanceOf = Effect.fnUntraced(function* (instanceId: ProviderInstanceId) {
    const host = yield* registry.host;
    const instance = yield* host.instance(instanceId);
    if (instance?.claudeSessions === undefined) {
      return yield* Effect.die("This Claude instance is no longer available");
    }
    return { ...instance.claudeSessions, snapshot: instance.snapshot };
  });
  return {
    orchestrationClaude: Effect.fn("OrtresdClaudeInstances.answer")(function* (payload: unknown) {
      const request = yield* decodeRequest(payload).pipe(Effect.orDie);
      switch (request.op) {
        case "catalog": {
          const instance = yield* instanceOf(request.providerInstanceId);
          return wireJson(yield* instance.catalog);
        }
        case "worker": {
          const host = yield* registry.host;
          return yield* host.worker;
        }
        case "started": {
          const instance = yield* instanceOf(request.providerInstanceId);
          return yield* instance.started(request.cwd).pipe(Effect.as(null));
        }
        case "usageLimits": {
          const { snapshot } = yield* instanceOf(request.providerInstanceId);
          return yield* snapshot.applyUsageLimits(request.report).pipe(Effect.as(null));
        }
        case "history": {
          const { method, sessionId, options } = request;
          return yield* Effect.tryPromise({
            try: () => runClaudeHistoryOperation(method, sessionId, options),
            catch: (error) => (error instanceof Error ? error.message : String(error)),
          }).pipe(
            Effect.map((result) => ({
              result: wireJson(Array.isArray(result) ? result.map(subagentMessage) : result),
            })),
            Effect.catch((failed) => Effect.succeed({ failed })),
          );
        }
      }
    }),
    /** Apart from the rest, because it waits for the instance's first status check. */
    orchestrationClaudeModels: Effect.fn("OrtresdClaudeInstances.models")(function* (
      payload: unknown,
    ) {
      const { providerInstanceId, cwd } = yield* decodeModelsRequest(payload).pipe(Effect.orDie);
      const instance = yield* instanceOf(providerInstanceId);
      return { models: yield* instance.reportedModels(cwd) };
    }),
  };
});
