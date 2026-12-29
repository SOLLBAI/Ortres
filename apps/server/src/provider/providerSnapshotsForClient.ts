// @effect-diagnostics nodeBuiltinImport:off - a digest taken inside a plain map
import * as NodeCrypto from "node:crypto";

import type { ServerProvider } from "@ortres/contracts";
import { sameUsageLimitCommandCoverage, withUsageLimitsCommands } from "@ortres/shared/usageLimits";
import * as Effect from "effect/Effect";
import * as Stream from "effect/Stream";

import type * as UsageLimitSources from "../usage/UsageLimitSources.ts";
import type * as ProviderInstanceRegistry from "./ProviderInstanceRegistry.ts";
import type * as ProviderRegistry from "./ProviderRegistry.ts";

// What an on-demand catalog client keeps of the machine catalog: full entries come from the
// cwd snapshot it fetches, and skill names and labels keep skill links working without one.
export function machineCatalogNames(provider: Pick<ServerProvider, "slashCommands" | "skills">) {
  return {
    slashCommands: provider.slashCommands.map(({ name }) => ({ name })),
    skills: provider.skills.map(({ description: _d, shortDescription: _s, ...skill }) => skill),
  };
}

// Stable across restarts, so a client's cached lists stay current until the catalog changes.
// It covers the full entries: a changed description or input hint must reach the client too.
export const machineCatalogDigest = (provider: Pick<ServerProvider, "slashCommands" | "skills">) =>
  NodeCrypto.createHash("sha256")
    .update(JSON.stringify([provider.slashCommands, provider.skills]))
    .digest("hex")
    .slice(0, 16);

// Names, or the digest that stands for them, still change the config when the machine catalog
// does, so the client refetches its cwd snapshot.
export function withoutWorkspaceSnapshots(
  providers: ReadonlyArray<ServerProvider>,
  catalogsPerCwd: ReadonlySet<string> = new Set(),
  catalogDigests = false,
): ServerProvider[] {
  return providers.map(({ workspaceSnapshots: _workspaceSnapshots, ...provider }) => {
    if (!catalogsPerCwd.has(provider.instanceId)) return provider;
    return catalogDigests
      ? {
          ...provider,
          slashCommands: [],
          skills: [],
          catalogDigest: machineCatalogDigest(provider),
        }
      : { ...provider, ...machineCatalogNames(provider) };
  });
}

/** What a config subscriber asked of the provider snapshots. */
export interface ProviderSnapshotOptions {
  readonly usageLimitsCommand: boolean;
  readonly workspaceSnapshotsOnDemand: boolean;
  readonly providerCatalogsOnDemand: boolean;
  readonly providerCatalogDigests: boolean;
}

// Only providers that can scan a cwd answer the client's on-demand catalog fetch.
// Read per update, since a replaced instance can change that.
export const catalogsPerCwdFor = (
  providerInstances: ProviderInstanceRegistry.ProviderInstanceRegistry["Service"],
  options: ProviderSnapshotOptions,
) =>
  options.workspaceSnapshotsOnDemand && options.providerCatalogsOnDemand
    ? providerInstances.listInstances.pipe(
        Effect.map(
          (instances) =>
            new Set(
              instances
                .filter((instance) => instance.snapshotForCwd !== undefined)
                .map((instance) => instance.instanceId),
            ),
        ),
      )
    : Effect.succeed(new Set<string>());

/** The providers as this subscriber sees them: those there are now, then each change. */
export const providerSnapshotsForClient = (
  services: {
    readonly providerRegistry: ProviderRegistry.ProviderRegistry["Service"];
    readonly providerInstances: ProviderInstanceRegistry.ProviderInstanceRegistry["Service"];
    readonly usageLimitSources: UsageLimitSources.UsageLimitSources["Service"];
  },
  options: ProviderSnapshotOptions,
) => {
  const { providerRegistry, providerInstances, usageLimitSources } = services;
  const currentCatalogsPerCwd = catalogsPerCwdFor(providerInstances, options);
  return Stream.zipLatestWith(
    // Seed the changes-only stream so early source refreshes pair with current providers.
    Stream.concat(Stream.fromEffect(providerRegistry.getProviders), providerRegistry.streamChanges),
    usageLimitSources.streamChanges.pipe(
      Stream.changesWith(options.usageLimitsCommand ? sameUsageLimitCommandCoverage : () => true),
    ),
    (providers, sources) =>
      options.usageLimitsCommand ? withUsageLimitsCommands(providers, sources) : providers,
  ).pipe(
    Stream.mapEffect((commandProviders) =>
      options.workspaceSnapshotsOnDemand
        ? currentCatalogsPerCwd.pipe(
            Effect.map((catalogsPerCwd) =>
              withoutWorkspaceSnapshots(
                commandProviders,
                catalogsPerCwd,
                options.providerCatalogDigests,
              ),
            ),
          )
        : Effect.succeed(commandProviders),
    ),
  );
};
