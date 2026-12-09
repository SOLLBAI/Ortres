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
  // A failed read must not leave another environment's items on screen.
  const items: ReadonlyArray<MarketplaceItem> =
    query.error === null ? (query.data?.items ?? []) : [];

  return {
    items,
    loading: environmentId !== null && query.data === null && query.error === null,
    error: query.error,
    refresh: query.refresh,
  };
}
