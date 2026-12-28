import {
  AcpRegistryOperationError,
  AcpRegistryUrlAuthAction,
  ProviderInstanceId,
} from "@ortres/contracts";
import * as AcpRegistryRuntimeCoordinator from "@ortres/provider-acp-registry/server/AcpRegistryRuntimeCoordinator";
import * as Context from "effect/Context";
import * as Deferred from "effect/Deferred";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Schema from "effect/Schema";

import * as ProviderSessionManager from "../orchestration-v2/ProviderSessionManager.ts";
import * as AcpRegistrySessions from "../provider/AcpRegistrySessions.ts";
import * as ProviderInstanceRegistry from "../provider/ProviderInstanceRegistry.ts";
import * as ProviderRegistry from "../provider/ProviderRegistry.ts";
import { wireJson } from "./OrtresdAcpSessions.ts";
import * as OrtresdWriteLeases from "./OrtresdWriteLeases.ts";

interface ManagementHost {
  readonly sessionManager: AcpRegistrySessions.AcpRegistrySessions["Service"]["sessionManager"];
  readonly coordinator: AcpRegistryRuntimeCoordinator.AcpRegistryRuntimeCoordinator["Service"];
  readonly closeInstance: ProviderSessionManager.ProviderSessionManagerV2["Service"]["closeInstance"];
  readonly refreshInstance: ProviderRegistry.ProviderRegistry["Service"]["refreshInstance"];
}

/**
 * The provider instances are built above `layerVcs`, where ortresd's requests are served.
 * `layerVcs` provides this registry empty and `layerRegister`, next to the runtime, fills it.
 * Until then a request dies, so ortresd hands the work back.
 */
export class OrtresdAcpManagement extends Context.Service<
  OrtresdAcpManagement,
  {
    readonly register: (host: ManagementHost) => Effect.Effect<void>;
    /** Dies while nothing is registered. */
    readonly host: Effect.Effect<ManagementHost>;
  }
>()("ortres/ortresd/OrtresdAcpManagement") {}

export const layer = Layer.sync(OrtresdAcpManagement, () => {
  let registered: ManagementHost | null = null;
  return {
    register: Effect.fn("OrtresdAcpManagement.register")(function* (host: ManagementHost) {
      yield* Effect.sync(() => {
        registered = host;
      });
    }),
    host: Effect.suspend(() =>
      registered === null
        ? Effect.die("No provider instances are registered yet")
        : Effect.succeed(registered),
    ),
  };
});

export const layerRegister = Layer.effectDiscard(
  Effect.gen(function* () {
    const registry = yield* OrtresdAcpManagement;
    const instances = yield* ProviderInstanceRegistry.ProviderInstanceRegistry;
    const sessions = yield* ProviderSessionManager.ProviderSessionManagerV2;
    const providers = yield* ProviderRegistry.ProviderRegistry;
    yield* registry.register({
      sessionManager: AcpRegistrySessions.makeSessionManager(instances),
      coordinator: yield* AcpRegistryRuntimeCoordinator.AcpRegistryRuntimeCoordinator,
      closeInstance: sessions.closeInstance,
      refreshInstance: providers.refreshInstance,
    });
  }),
);

/** Past the 60 s ortresd gives an agent, for an operation whose close never came. */
export const OPERATION_TTL = Duration.seconds(90);

const decodeInstance = Schema.decodeUnknownEffect(
  Schema.Struct({ instanceId: ProviderInstanceId }),
);
const decodeOpen = Schema.decodeUnknownEffect(
  Schema.Struct({
    operationId: Schema.String,
    instanceId: ProviderInstanceId,
    cwd: Schema.String,
  }),
);
const decodeOperation = Schema.decodeUnknownEffect(Schema.Struct({ operationId: Schema.String }));
const decodeUrlAuth = Schema.decodeUnknownEffect(
  Schema.Struct({
    operationId: Schema.String,
    instanceId: ProviderInstanceId,
    action: AcpRegistryUrlAuthAction,
  }),
);
const decodeLeaseId = Schema.decodeUnknownEffect(OrtresdWriteLeases.LeaseIdInput);
const encodeOperationError = Schema.encodeEffect(AcpRegistryOperationError);

/** ortresd passes `refused` on to the client as it is. */
const orRefused = <A, R>(effect: Effect.Effect<A, AcpRegistryOperationError, R>) =>
  effect.pipe(
    Effect.catch((error) =>
      encodeOperationError(error).pipe(
        Effect.orDie,
        Effect.map((refused) => ({ refused })),
      ),
    ),
  );

/**
 * For ortresd's `server.listAcpRegistry*`, `server.setAcpRegistryProvider`,
 * `server.disableAcpRegistryProvider` and `server.deleteAcpRegistrySession`. ortresd runs the
 * agent; the instances, their probed capabilities, the sign-in prompts, the live sessions and
 * the session mutation permit stay here.
 */
export const makeHandlers = Effect.gen(function* () {
  const registry = yield* OrtresdAcpManagement;
  const scope = yield* Effect.scope;
  const operations = new Map<string, Deferred.Deferred<void>>();
  const leases = yield* OrtresdWriteLeases.make({
    resolveRepository: () => Effect.void,
    withFileLock: (_files, effect) => effect,
    withSharedConfigLock: (_cwd, effect) => effect,
    withWorkspaceLease: (_cwd, effect) => effect,
    withCheckoutLease: (_cwd, effect) =>
      Effect.flatMap(registry.host, ({ coordinator }) => coordinator.withSessionMutation(effect)),
    invalidateRefs: () => Effect.void,
    claimStatusFetch: () => Effect.void,
  });

  const close = (operationId: string) =>
    Effect.suspend(() => {
      const closed = operations.get(operationId);
      return closed === undefined ? Effect.void : Deferred.succeed(closed, undefined);
    }).pipe(Effect.as(null));

  /** Keeps what the driver made for the agent, such as a settings folder, until the close. */
  const open = Effect.fn("OrtresdAcpManagement.open")(function* (payload: unknown) {
    const { operationId, instanceId, cwd } = yield* decodeOpen(payload).pipe(Effect.orDie);
    const { sessionManager } = yield* registry.host;
    const closed = yield* Deferred.make<void>();
    const opened = yield* Deferred.make<unknown>();
    if (operations.has(operationId)) {
      return yield* Effect.die(`ACP operation ${operationId} is already open`);
    }
    operations.set(operationId, closed);
    yield* orRefused(
      sessionManager(instanceId).pipe(Effect.flatMap(({ manager }) => manager.agent(cwd))),
    ).pipe(
      Effect.flatMap((agent) => Deferred.succeed(opened, wireJson(agent))),
      Effect.andThen(Effect.sleep(OPERATION_TTL)),
      Effect.scoped,
      Effect.raceFirst(Deferred.await(closed)),
      Effect.onExit(() => Deferred.die(opened, `ACP operation ${operationId} was closed`)),
      Effect.ensuring(Effect.sync(() => operations.delete(operationId))),
      Effect.forkIn(scope),
    );
    return yield* Deferred.await(opened).pipe(Effect.onInterrupt(() => close(operationId)));
  });

  return {
    acpManagementInstance: Effect.fn("OrtresdAcpManagement.acpManagementInstance")(function* (
      payload: unknown,
    ) {
      const { instanceId } = yield* decodeInstance(payload).pipe(Effect.orDie);
      const { sessionManager } = yield* registry.host;
      return yield* orRefused(
        Effect.gen(function* () {
          const { instance } = yield* sessionManager(instanceId);
          const snapshot = yield* instance.snapshot.getSnapshot;
          return {
            driver: instance.driverKind,
            canList: snapshot.nativeSessions?.canList === true,
            canDelete: snapshot.nativeSessions?.canDelete === true,
            configurableProviders: snapshot.configurableProviders === true,
            canLogout: snapshot.auth.canLogout === true,
          };
        }),
      );
    }),
    acpManagementOpen: open,
    acpManagementClose: (payload: unknown) =>
      decodeOperation(payload).pipe(
        Effect.orDie,
        Effect.flatMap(({ operationId }) => close(operationId)),
      ),
    /** Whether the user agreed to open the sign-in page the agent asks for. */
    acpManagementUrlAuth: Effect.fn("OrtresdAcpManagement.acpManagementUrlAuth")(function* (
      payload: unknown,
    ) {
      const { operationId, instanceId, action } = yield* decodeUrlAuth(payload).pipe(Effect.orDie);
      const { coordinator } = yield* registry.host;
      const closed = operations.get(operationId);
      if (closed === undefined) return false;
      return yield* coordinator
        .requestUrlAuthentication(instanceId, action)
        .pipe(Effect.raceFirst(Deferred.await(closed).pipe(Effect.as(false))));
    }),
    acpManagementCloseSessions: Effect.fn("OrtresdAcpManagement.acpManagementCloseSessions")(
      function* (payload: unknown) {
        const { instanceId } = yield* decodeInstance(payload).pipe(Effect.orDie);
        const { closeInstance } = yield* registry.host;
        yield* closeInstance(instanceId).pipe(Effect.orDie);
        return null;
      },
    ),
    /** After ortresd changed a provider: drops what the last probe found and probes again. */
    acpManagementConfigured: Effect.fn("OrtresdAcpManagement.acpManagementConfigured")(function* (
      payload: unknown,
    ) {
      const { instanceId } = yield* decodeInstance(payload).pipe(Effect.orDie);
      const { sessionManager, refreshInstance } = yield* registry.host;
      const { manager } = yield* sessionManager(instanceId).pipe(Effect.orDie);
      yield* manager.providersChanged;
      yield* refreshInstance(instanceId);
      return null;
    }),
    /** After ortresd signed the agent out. */
    acpManagementRefresh: Effect.fn("OrtresdAcpManagement.acpManagementRefresh")(function* (
      payload: unknown,
    ) {
      const { instanceId } = yield* decodeInstance(payload).pipe(Effect.orDie);
      const { refreshInstance } = yield* registry.host;
      yield* refreshInstance(instanceId);
      return null;
    }),
    acpManagementDeleteLease: (payload: unknown) =>
      decodeLeaseId(payload).pipe(
        Effect.orDie,
        Effect.flatMap(({ leaseId }) => leases.acquire({ leaseId, cwd: "", lock: "checkout" })),
      ),
    acpManagementDeleteLeaseRenew: (payload: unknown) =>
      decodeLeaseId(payload).pipe(
        Effect.orDie,
        Effect.flatMap(({ leaseId }) => leases.renew(leaseId)),
      ),
    acpManagementDeleteLeaseRelease: (payload: unknown) =>
      decodeLeaseId(payload).pipe(
        Effect.orDie,
        Effect.flatMap(({ leaseId }) => leases.release(leaseId)),
      ),
  };
});
