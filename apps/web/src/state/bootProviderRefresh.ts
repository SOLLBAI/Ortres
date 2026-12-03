import type { EnvironmentId } from "@t3tools/contracts";

/** Environments whose providers were re-discovered by this page load. */
const refreshedEnvironmentIds = new Set<EnvironmentId>();

/**
 * Connected environments to re-discover now. The server keeps the previous
 * session's discovery snapshot, so a window reload replays it unless the client
 * asks again. Each environment is refreshed at most once per page load.
 */
export function takeBootProviderRefreshTargets(
  environments: ReadonlyArray<{
    readonly environmentId: EnvironmentId;
    readonly connection: { readonly phase: string };
  }>,
): EnvironmentId[] {
  const targets: EnvironmentId[] = [];
  for (const environment of environments) {
    if (environment.connection.phase !== "connected") continue;
    if (refreshedEnvironmentIds.has(environment.environmentId)) continue;
    refreshedEnvironmentIds.add(environment.environmentId);
    targets.push(environment.environmentId);
  }
  return targets;
}

export function resetBootProviderRefreshForTest(): void {
  refreshedEnvironmentIds.clear();
}
