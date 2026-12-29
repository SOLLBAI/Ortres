import {
  ProviderDriverKind,
  ProviderInstanceId,
  ServerProvider,
  ServerProviderUpdateState,
} from "@ortres/contracts";
import {
  invalidateLatestProviderVersion,
  resolveLatestProviderVersion,
  type ProviderMaintenanceCapabilities,
} from "@ortres/provider-core/server/maintenanceResolver";
import * as ProviderLatestVersions from "@ortres/provider-core/server/ProviderLatestVersions";
import * as Context from "effect/Context";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Schema from "effect/Schema";
import { HttpClient } from "effect/http";

import * as ModelManifest from "../provider/ModelManifest.ts";
import * as ProviderInstallationGate from "../provider/ProviderInstallationGate.ts";
import * as ProviderRegistry from "../provider/ProviderRegistry.ts";
import * as OrtresdWriteLeases from "./OrtresdWriteLeases.ts";

type Registry = Pick<
  ProviderRegistry.ProviderRegistry["Service"],
  | "getProviders"
  | "refreshInstance"
  | "refreshAfterUpdate"
  | "getProviderMaintenanceCapabilitiesForInstance"
  | "setProviderMaintenanceActionState"
>;

interface UpdateHost {
  readonly registry: Registry;
  readonly update: ProviderInstallationGate.ProviderInstallationGate["Service"]["update"];
  readonly manifest: Effect.Effect<ModelManifest.ModelManifestData>;
  readonly latestVersion: (
    capabilities: ProviderMaintenanceCapabilities,
  ) => Effect.Effect<string | null>;
  readonly invalidateLatestVersion: (
    capabilities: ProviderMaintenanceCapabilities,
  ) => Effect.Effect<void>;
}

/**
 * The provider registry is built above `layerVcs`, where ortresd's requests are served. `layerVcs`
 * provides this registry empty and `layerRegister`, next to the runtime, fills it. Until then a
 * request dies, so ortresd hands the update back.
 */
export class OrtresdProviderUpdates extends Context.Service<
  OrtresdProviderUpdates,
  {
    readonly register: (host: UpdateHost) => Effect.Effect<void>;
    /** Dies while nothing is registered. */
    readonly host: Effect.Effect<UpdateHost>;
  }
>()("ortres/ortresd/OrtresdProviderUpdates") {}

export const layer = Layer.sync(OrtresdProviderUpdates, () => {
  let registered: UpdateHost | null = null;
  return {
    register: Effect.fn("OrtresdProviderUpdates.register")(function* (host: UpdateHost) {
      yield* Effect.sync(() => {
        registered = host;
      });
    }),
    host: Effect.suspend(() =>
      registered === null
        ? Effect.die("No provider registry is registered yet")
        : Effect.succeed(registered),
    ),
  };
});

export const layerRegister = Layer.effectDiscard(
  Effect.gen(function* () {
    const registry = yield* ProviderRegistry.ProviderRegistry;
    const gate = yield* ProviderInstallationGate.ProviderInstallationGate;
    const manifest = yield* ModelManifest.ModelManifest;
    const latestVersions = yield* ProviderLatestVersions.ProviderLatestVersions;
    const httpClient = yield* HttpClient.HttpClient;
    yield* (yield* OrtresdProviderUpdates).register({
      registry,
      update: gate.update,
      manifest: manifest.current,
      latestVersion: (capabilities) =>
        resolveLatestProviderVersion(capabilities).pipe(
          Effect.provideService(ProviderLatestVersions.ProviderLatestVersions, latestVersions),
          Effect.provideService(HttpClient.HttpClient, httpClient),
        ),
      invalidateLatestVersion: (capabilities) =>
        invalidateLatestProviderVersion(capabilities).pipe(
          Effect.provideService(ProviderLatestVersions.ProviderLatestVersions, latestVersions),
        ),
    });
  }),
);

const Instance = { instanceId: ProviderInstanceId, provider: ProviderDriverKind };
const decodeInstance = Schema.decodeUnknownEffect(Schema.Struct(Instance));
const decodeInstanceId = Schema.decodeUnknownEffect(
  Schema.Struct({ instanceId: ProviderInstanceId }),
);
const decodeCapabilities = Schema.decodeUnknownEffect(
  Schema.Struct({ ...Instance, fresh: Schema.Boolean }),
);
const decodeCompatibility = Schema.decodeUnknownEffect(
  Schema.Struct({ provider: ProviderDriverKind, version: Schema.NullOr(Schema.String) }),
);
const decodeState = Schema.decodeUnknownEffect(
  Schema.Struct({
    instanceId: ProviderInstanceId,
    state: ServerProviderUpdateState,
    targetVersion: Schema.NullOr(Schema.String),
  }),
);
const decodeHold = Schema.decodeUnknownEffect(
  Schema.Struct({
    leaseId: Schema.String,
    providerInstanceIds: Schema.Array(ProviderInstanceId),
  }),
);
const decodeLeaseId = Schema.decodeUnknownEffect(OrtresdWriteLeases.LeaseIdInput);
const encodeProviders = Schema.encodeEffect(Schema.Array(ServerProvider));

/** An update waits for the turns that run, which have no limit; ortresd waits a little longer. */
const UPDATE_WAIT = Duration.days(7);

const wireCapabilities = (capabilities: ProviderMaintenanceCapabilities) => {
  const { update } = capabilities;
  const env = Object.entries(update?.env ?? {});
  return {
    packageName: capabilities.packageName,
    ownComparison: capabilities.compareVersions !== undefined,
    update: update && {
      command: update.command,
      executable: update.executable,
      args: update.args,
      lockKey: update.lockKey,
      env: update.env
        ? Object.fromEntries(env.filter((entry): entry is [string, string] => entry[1] != null))
        : null,
      // The updater must not inherit these.
      unsetEnv: env.flatMap(([name, value]) => (value == null ? [name] : [])),
    },
  };
};

/**
 * For the provider updates ortresd runs (provider_maintenance_runner/node.rs). This server has
 * the provider instances: it finds their installers, probes them, keeps their update state and
 * holds their work while an installer runs.
 */
export const makeHandlers = Effect.gen(function* () {
  const updates = yield* OrtresdProviderUpdates;
  // Their lookups are functions, so they stay here. An instance has one update at a time.
  const lastFresh = new Map<ProviderInstanceId, ProviderMaintenanceCapabilities>();
  const lastFreshOf = (instanceId: ProviderInstanceId) =>
    Effect.suspend(() => {
      const capabilities = lastFresh.get(instanceId);
      return capabilities === undefined
        ? Effect.die("No maintenance capabilities were read for this provider")
        : Effect.succeed(capabilities);
    });
  // `cwd` carries the instances.
  const holds = yield* OrtresdWriteLeases.make({
    acquireTimeout: UPDATE_WAIT,
    resolveRepository: () => Effect.void,
    withFileLock: (_files, effect) => effect,
    withSharedConfigLock: (_instanceIds, effect) => effect,
    withWorkspaceLease: (_instanceIds, effect) => effect,
    withCheckoutLease: (instanceIds, effect) =>
      Effect.flatMap(updates.host, (host) =>
        host.update(
          instanceIds.split(" ").map((instanceId) => ProviderInstanceId.make(instanceId)),
          effect,
        ),
      ),
    invalidateRefs: () => Effect.void,
    claimStatusFetch: () => Effect.void,
  });
  return {
    providerUpdateProviders: () =>
      updates.host.pipe(
        Effect.flatMap((host) => host.registry.getProviders),
        Effect.flatMap(encodeProviders),
        Effect.orDie,
      ),
    providerUpdateRefresh: (payload: unknown) =>
      Effect.gen(function* () {
        const { instanceId } = yield* decodeInstanceId(payload);
        const { registry } = yield* updates.host;
        return yield* encodeProviders(yield* registry.refreshInstance(instanceId));
      }).pipe(Effect.orDie),
    providerUpdateRefreshAfter: (payload: unknown) =>
      Effect.gen(function* () {
        const { instanceId, provider } = yield* decodeInstance(payload);
        const { registry } = yield* updates.host;
        return yield* encodeProviders(yield* registry.refreshAfterUpdate(provider, instanceId));
      }).pipe(Effect.orDie),
    providerUpdateCapabilities: (payload: unknown) =>
      Effect.gen(function* () {
        const { instanceId, provider, fresh } = yield* decodeCapabilities(payload);
        const { registry } = yield* updates.host;
        const capabilities = yield* registry.getProviderMaintenanceCapabilitiesForInstance(
          instanceId,
          provider,
          { fresh },
        );
        if (fresh) lastFresh.set(instanceId, capabilities);
        return wireCapabilities(capabilities);
      }).pipe(Effect.orDie),
    providerUpdateLatestVersion: (payload: unknown) =>
      Effect.gen(function* () {
        const { instanceId } = yield* decodeInstanceId(payload);
        const host = yield* updates.host;
        return yield* host.latestVersion(yield* lastFreshOf(instanceId));
      }).pipe(Effect.orDie),
    providerUpdateInvalidateLatest: (payload: unknown) =>
      Effect.gen(function* () {
        const { instanceId } = yield* decodeInstanceId(payload);
        const host = yield* updates.host;
        yield* host.invalidateLatestVersion(yield* lastFreshOf(instanceId));
        return null;
      }).pipe(Effect.orDie),
    providerUpdateCompatibility: (payload: unknown) =>
      Effect.gen(function* () {
        const { provider, version } = yield* decodeCompatibility(payload);
        const { manifest } = yield* updates.host;
        return ModelManifest.providerCompatibility(yield* manifest, provider, version) ?? null;
      }).pipe(Effect.orDie),
    providerUpdateState: (payload: unknown) =>
      Effect.gen(function* () {
        const { instanceId, state, targetVersion } = yield* decodeState(payload);
        const { registry } = yield* updates.host;
        const providers = yield* registry.setProviderMaintenanceActionState({
          instanceId,
          action: "update",
          state,
          targetVersion: targetVersion ?? undefined,
        });
        // ortresd reads the providers only once the update ended.
        return state.status === "queued" || state.status === "running"
          ? []
          : yield* encodeProviders(providers);
      }).pipe(Effect.orDie),
    providerUpdateHold: (payload: unknown) =>
      decodeHold(payload).pipe(
        Effect.orDie,
        Effect.flatMap(({ leaseId, providerInstanceIds }) =>
          holds.acquire({ leaseId, cwd: providerInstanceIds.join(" "), lock: "checkout" }),
        ),
      ),
    providerUpdateHoldRenew: (payload: unknown) =>
      decodeLeaseId(payload).pipe(
        Effect.orDie,
        Effect.flatMap(({ leaseId }) => holds.renew(leaseId)),
      ),
    providerUpdateHoldRelease: (payload: unknown) =>
      decodeLeaseId(payload).pipe(
        Effect.orDie,
        Effect.flatMap(({ leaseId }) => holds.release(leaseId)),
      ),
  };
});
