import { type ServerProvider, ServerProviders } from "@ortres/contracts";
import { withUsageLimitsCommand } from "@ortres/shared/usageLimits";
import * as Effect from "effect/Effect";
import * as Schema from "effect/Schema";

import * as ProviderInstanceRegistry from "../provider/ProviderInstanceRegistry.ts";
import { machineCatalogDigest } from "../provider/providerSnapshotsForClient.ts";

const encodeProviders = Schema.encodeEffect(Schema.toCodecJson(ServerProviders));

/** The providers as ortresd composes them for a client (server_providers.rs). */
export interface ProviderList {
  readonly providers: unknown;
  /**
   * Of each provider that can scan a cwd, the digest of its machine catalog without and with the
   * usage limits command, which ortresd adds.
   */
  readonly catalogs: Readonly<Record<string, readonly [string, string]>>;
}

export const make = Effect.gen(function* () {
  const instances = yield* ProviderInstanceRegistry.ProviderInstanceRegistry;
  return Effect.fn("OrtresdProviderList.read")(function* (
    providers: ReadonlyArray<ServerProvider>,
    options: { readonly workspaceSnapshots: boolean; readonly catalogs: boolean },
  ) {
    const perCwd = new Set(
      options.catalogs
        ? (yield* instances.listInstances)
            .filter((instance) => instance.snapshotForCwd !== undefined)
            .map((instance) => instance.instanceId)
        : [],
    );
    const list: ProviderList = {
      providers: yield* encodeProviders(
        options.workspaceSnapshots
          ? providers
          : providers.map(({ workspaceSnapshots: _, ...provider }) => provider),
      ).pipe(Effect.orDie),
      catalogs: Object.fromEntries(
        providers
          .filter((provider) => perCwd.has(provider.instanceId))
          .map((provider) => [
            provider.instanceId,
            [
              machineCatalogDigest(provider),
              machineCatalogDigest(withUsageLimitsCommand(provider)),
            ],
          ]),
      ),
    };
    return list;
  });
});
