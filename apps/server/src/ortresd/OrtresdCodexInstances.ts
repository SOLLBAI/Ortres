import {
  InferenceApiProtocol,
  ProviderInstanceId,
  ProviderSetupError,
  ProviderUsageLimitsUpdate,
  ThreadId,
  type ServerProviderCompatibilityAdvisory,
} from "@ortres/contracts";
import type { ProviderInstance } from "@ortres/provider-core/server/driver";
import * as InferenceGateway from "@ortres/provider-core/server/inferenceGateway";
import type { ProviderUsageLimitsReport } from "@ortres/provider-core/server/snapshot";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Layer from "effect/Layer";
import * as Schema from "effect/Schema";
import * as Scope from "effect/Scope";

import * as CodexInstallation from "../provider/CodexInstallation.ts";
import * as ProviderInstanceRegistry from "../provider/ProviderInstanceRegistry.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";
import * as OrtresdTables from "./OrtresdTables.ts";
import * as OrtresdWriteLeases from "./OrtresdWriteLeases.ts";

type ManagedRuntime = Effect.Success<NonNullable<ProviderInstance["managedRuntime"]>>;

interface CodexInstancesHost {
  readonly runtime: (
    instanceId: ProviderInstanceId,
  ) => Effect.Effect<ManagedRuntime, ProviderSetupError, Scope.Scope>;
  readonly compatibility: (
    version: string,
  ) => Effect.Effect<ServerProviderCompatibilityAdvisory | undefined>;
  readonly applyUsageLimits: (
    instanceId: ProviderInstanceId,
    report: ProviderUsageLimitsReport,
  ) => Effect.Effect<void>;
  readonly gateway: (
    instanceId: ProviderInstanceId,
    protocol: InferenceApiProtocol,
  ) => Effect.Effect<InferenceGateway.ManagedServerResolution | undefined>;
  readonly credential: (
    instanceId: ProviderInstanceId,
    protocol: InferenceApiProtocol,
  ) => Effect.Effect<InferenceGateway.ManagedServerCredential | undefined, never, Scope.Scope>;
  readonly attributeSessions: InferenceGateway.InferenceGatewayAccess["Service"]["attributeSessions"];
}

/**
 * What ortresd's Codex adapter asks of the instances this server owns, so that nothing is probed
 * or signed in twice. `layerVcs` provides it empty and `layerRegister`, next to the runtime,
 * fills it.
 */
export class OrtresdCodexInstances extends Context.Service<
  OrtresdCodexInstances,
  {
    readonly register: (host: CodexInstancesHost) => Effect.Effect<void>;
    /** Dies while nothing is registered. */
    readonly host: Effect.Effect<CodexInstancesHost>;
  }
>()("ortres/ortresd/OrtresdCodexInstances") {}

export const layer = Layer.sync(OrtresdCodexInstances, () => {
  let registered: CodexInstancesHost | null = null;
  return {
    register: Effect.fn("OrtresdCodexInstances.register")(function* (host: CodexInstancesHost) {
      yield* Effect.sync(() => {
        registered = host;
      });
    }),
    host: Effect.suspend(() =>
      registered === null
        ? Effect.die("No Codex instances are registered yet")
        : Effect.succeed(registered),
    ),
  };
});

export const layerRegister = Layer.effectDiscard(
  Effect.gen(function* () {
    const registry = yield* OrtresdCodexInstances;
    const instances = yield* ProviderInstanceRegistry.ProviderInstanceRegistry;
    const installation = yield* CodexInstallation.CodexInstallation;
    const gateway = yield* InferenceGateway.InferenceGatewayAccess;
    yield* registry.register({
      runtime: (instanceId) =>
        Effect.flatMap(
          instances.getInstance(instanceId),
          (instance) =>
            instance?.managedRuntime ??
            Effect.fail(
              new ProviderSetupError({
                instanceId,
                operation: "runtime",
                detail: "Ortres does not manage the sign-in of this Codex instance.",
              }),
            ),
        ),
      compatibility: installation.compatibility,
      applyUsageLimits: (instanceId, report) =>
        Effect.flatMap(
          instances.getInstance(instanceId),
          (instance) => instance?.snapshot.applyUsageLimits(report) ?? Effect.void,
        ),
      gateway: gateway.resolve,
      credential: gateway.instanceCredential,
      attributeSessions: gateway.attributeSessions,
    });
  }),
);

const decodeThread = Schema.decodeUnknownEffect(Schema.NullOr(ThreadId));

const decodeRequest = Schema.decodeUnknownEffect(
  Schema.Union([
    Schema.Struct({
      op: Schema.Literal("runtime"),
      leaseId: Schema.String,
      providerInstanceId: ProviderInstanceId,
    }),
    Schema.Struct({ op: Schema.Literal("runtimeRenew"), leaseId: Schema.String }),
    Schema.Struct({ op: Schema.Literal("runtimeRelease"), leaseId: Schema.String }),
    Schema.Struct({ op: Schema.Literal("compatibility"), version: Schema.String }),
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
    Schema.Struct({
      op: Schema.Literal("gateway"),
      providerInstanceId: ProviderInstanceId,
      protocol: InferenceApiProtocol,
    }),
    Schema.Struct({
      op: Schema.Literal("gatewayCredential"),
      leaseId: Schema.String,
      providerInstanceId: ProviderInstanceId,
      protocol: InferenceApiProtocol,
    }),
    Schema.Struct({ op: Schema.Literal("gatewayRelease"), leaseId: Schema.String }),
  ]),
);

export const makeHandlers = Effect.gen(function* () {
  const registry = yield* OrtresdCodexInstances;
  const ortresd = yield* OrtresdInternal.OrtresdThreadCalls;
  /** The thread behind a session of a process that ortresd runs. Unknown without an answer. */
  const threadOf = (instanceId: ProviderInstanceId) =>
    Effect.fn("OrtresdCodexInstances.threadOf")((sessionId: string) =>
      ortresd["internal.orchestration.call"]({
        method: "sessions.harnessThread",
        input: { instanceId, sessionId },
      }).pipe(
        Effect.flatMap(decodeThread),
        Effect.map((threadId) => threadId ?? undefined),
        Effect.catchCause((cause) =>
          Effect.as(
            Effect.logWarning("ortresd did not name the thread of a session", { cause }),
            undefined,
          ),
        ),
      ),
    );
  /** The runtime requests being answered, by lease. */
  const asked = new Map<
    string,
    { readonly instanceId: ProviderInstanceId; answer: { readonly [key: string]: unknown } | null }
  >();
  const credentials = new Map<string, Parameters<typeof Scope.close>[0]>();
  // The git leases' lifecycle over a runtime: `cwd` carries the lease's own id. A session in
  // ortresd keeps its lease for as long as its Codex runs, so the runtime is not replaced.
  const leases = yield* OrtresdWriteLeases.make({
    resolveRepository: () => Effect.void,
    withFileLock: (_files, effect) => effect,
    withSharedConfigLock: (_leaseId, effect) => effect,
    withWorkspaceLease: (_leaseId, effect) => effect,
    withCheckoutLease: (leaseId, effect) => {
      const request = asked.get(leaseId);
      if (request === undefined) return Effect.die("No Codex runtime was asked for");
      return registry.host.pipe(
        Effect.flatMap((host) => host.runtime(request.instanceId)),
        Effect.tap((runtime) =>
          Effect.sync(() => {
            request.answer = { runtime: OrtresdTables.wireInput(runtime) };
          }),
        ),
        Effect.andThen(effect),
        Effect.scoped,
        Effect.catch(({ instanceId, operation, detail }) =>
          Effect.sync(() => {
            request.answer = { refused: { instanceId, operation, detail } };
          }),
        ),
      );
    },
    invalidateRefs: () => Effect.void,
    claimStatusFetch: () => Effect.void,
  });
  const runtime = (leaseId: string, instanceId: ProviderInstanceId) =>
    Effect.suspend(() => {
      const request: { instanceId: ProviderInstanceId; answer: { [key: string]: unknown } | null } =
        { instanceId, answer: null };
      asked.set(leaseId, request);
      return leases.acquire({ leaseId, cwd: leaseId, lock: "checkout" }).pipe(
        Effect.map(() => request.answer),
        Effect.catchCause((cause) =>
          request.answer !== null && "refused" in request.answer
            ? Effect.succeed(request.answer)
            : Effect.failCause(cause),
        ),
        Effect.ensuring(Effect.sync(() => asked.delete(leaseId))),
      );
    });
  return {
    orchestrationCodex: Effect.fn("OrtresdCodexInstances.answer")(function* (payload: unknown) {
      const request = yield* decodeRequest(payload).pipe(Effect.orDie);
      switch (request.op) {
        case "runtime":
          return yield* runtime(request.leaseId, request.providerInstanceId);
        case "runtimeRenew":
          return yield* leases.renew(request.leaseId);
        case "runtimeRelease":
          return yield* leases.release(request.leaseId);
        case "compatibility": {
          const host = yield* registry.host;
          return { advisory: (yield* host.compatibility(request.version)) ?? null };
        }
        case "usageLimits": {
          const host = yield* registry.host;
          return yield* host
            .applyUsageLimits(request.providerInstanceId, request.report)
            .pipe(Effect.as(null));
        }
        case "gateway": {
          const host = yield* registry.host;
          const resolution = yield* host.gateway(request.providerInstanceId, request.protocol);
          return { resolution: resolution ?? null };
        }
        case "gatewayCredential": {
          const host = yield* registry.host;
          const scope = yield* Scope.make("sequential");
          const held = yield* host
            .credential(request.providerInstanceId, request.protocol)
            .pipe(Effect.provideService(Scope.Scope, scope));
          if (held === undefined) {
            yield* Scope.close(scope, Exit.void);
            return null;
          }
          yield* host
            .attributeSessions(request.providerInstanceId, threadOf(request.providerInstanceId))
            .pipe(Effect.provideService(Scope.Scope, scope));
          const previous = credentials.get(request.leaseId);
          if (previous !== undefined) yield* Scope.close(previous, Exit.void);
          credentials.set(request.leaseId, scope);
          return { server: held.server, credential: held.credential };
        }
        case "gatewayRelease": {
          const scope = credentials.get(request.leaseId);
          if (scope !== undefined) {
            credentials.delete(request.leaseId);
            yield* Scope.close(scope, Exit.void);
          }
          return null;
        }
      }
    }),
  };
});
