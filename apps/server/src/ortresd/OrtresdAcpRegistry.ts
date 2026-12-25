import * as AcpRegistrySupport from "@ortres/provider-acp-registry/server/AcpRegistrySupport";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Schema from "effect/Schema";

import * as OrtresdWriteLeases from "./OrtresdWriteLeases.ts";

type Catalog = AcpRegistrySupport.AcpRegistryCatalog["Service"];

/**
 * The ACP catalog is built above `layerVcs`, where ortresd's requests are served. `layerVcs`
 * provides this registry empty and `layerRegister`, next to the runtime, fills it. Until then a
 * request dies, so ortresd hands its search or uninstall back.
 */
export class OrtresdAcpRegistry extends Context.Service<
  OrtresdAcpRegistry,
  {
    readonly register: (catalog: Catalog) => Effect.Effect<void>;
    /** Dies while no catalog is registered. */
    readonly catalog: Effect.Effect<Catalog>;
  }
>()("ortres/ortresd/OrtresdAcpRegistry") {}

export const layer = Layer.sync(OrtresdAcpRegistry, () => {
  let registered: Catalog | null = null;
  return {
    register: Effect.fn("OrtresdAcpRegistry.register")(function* (catalog: Catalog) {
      yield* Effect.sync(() => {
        registered = catalog;
      });
    }),
    catalog: Effect.suspend(() =>
      registered === null
        ? Effect.die("No ACP registry catalog is registered yet")
        : Effect.succeed(registered),
    ),
  };
});

/** Registers the catalog ws.ts serves, whose permits and reservations the drivers share. */
export const layerRegister = Layer.effectDiscard(
  Effect.gen(function* () {
    const registry = yield* OrtresdAcpRegistry;
    yield* registry.register(yield* AcpRegistrySupport.AcpRegistryCatalog);
  }),
);

const decodeSearchHost = Schema.decodeUnknownEffect(Schema.Struct({ reloadIndex: Schema.Boolean }));
const decodeLease = Schema.decodeUnknownEffect(
  Schema.Struct({ leaseId: Schema.String, agentId: Schema.String }),
);
const decodeLeaseId = Schema.decodeUnknownEffect(OrtresdWriteLeases.LeaseIdInput);

/**
 * For ortresd's `server.searchAcpRegistry` and `server.uninstallAcpRegistryManagedBinary`. An
 * uninstall lease holds the settings lock and the agent's install permit while ortresd deletes;
 * it is refused, and the uninstall comes back here, for an agent in use or just prepared.
 */
export const makeHandlers = Effect.gen(function* () {
  const registry = yield* OrtresdAcpRegistry;
  // The git leases' lifecycle over another lock: `cwd` carries the agent id.
  const leases = yield* OrtresdWriteLeases.make({
    resolveRepository: () => Effect.void,
    withFileLock: (_files, effect) => effect,
    withSharedConfigLock: (_agentId, effect) => effect,
    withCheckoutLease: (agentId, effect) =>
      registry.catalog.pipe(
        Effect.flatMap((catalog) => catalog.whileUninstallable(agentId, () => effect)),
        Effect.orDie,
        Effect.asVoid,
      ),
    invalidateRefs: () => Effect.void,
    claimStatusFetch: () => Effect.void,
  });
  return {
    acpRegistrySearchHost: (payload: unknown) =>
      decodeSearchHost(payload).pipe(
        Effect.orDie,
        Effect.flatMap((input) =>
          Effect.flatMap(registry.catalog, (catalog) => catalog.searchHost(input)),
        ),
      ),
    acpRegistryUninstallLease: (payload: unknown) =>
      decodeLease(payload).pipe(
        Effect.orDie,
        Effect.flatMap(({ leaseId, agentId }) =>
          leases.acquire({ leaseId, cwd: agentId, lock: "checkout" }),
        ),
      ),
    acpRegistryUninstallLeaseRenew: (payload: unknown) =>
      decodeLeaseId(payload).pipe(
        Effect.orDie,
        Effect.flatMap(({ leaseId }) => leases.renew(leaseId)),
      ),
    acpRegistryUninstallLeaseRelease: (payload: unknown) =>
      decodeLeaseId(payload).pipe(
        Effect.orDie,
        Effect.flatMap(({ leaseId }) => leases.release(leaseId)),
      ),
  };
});
