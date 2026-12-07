import type { EnvironmentId, MarketplaceItem } from "@t3tools/contracts";

import { useEnvironmentQuery } from "~/state/query";
import { serverEnvironment } from "~/state/server";

/**
 * Subscribes to the environment's marketplace snapshot, so changes made elsewhere (CLI, another
 * client) refresh the installed capabilities without a manual reload.
 */
export function useMarketplaceCatalog(environmentId: EnvironmentId | null) {
  const query = useEnvironmentQuery(
    environmentId === null ? null : serverEnvironment.marketplaceLive({ environmentId, input: {} }),
  );
  const items: ReadonlyArray<MarketplaceItem> = query.data?.items ?? [];

  return {
    items,
    loading: environmentId !== null && query.data === null && query.error === null,
    error: query.error,
    refresh: query.refresh,
  };
}
