/* oxlint-disable react/exhaustive-effect-dependencies, react/set-state-in-effect, t3code/no-unreasoned-state-sync -- synchronizes installed Marketplace resources into the existing agent workspace */
import type { EnvironmentId, MarketplaceItem } from "@t3tools/contracts";
import { RegistryContext } from "@effect/atom-react";
import { runAtomCommand, squashAtomCommandFailure } from "@t3tools/client-runtime/state/runtime";
import { msg, useMessages } from "gt-react";
import { useContext, useEffect, useState } from "react";

import { serverEnvironment } from "~/state/server";

export function useMarketplaceCatalog(environmentId: EnvironmentId | null) {
  const registry = useContext(RegistryContext);
  const m = useMessages();
  const [items, setItems] = useState<ReadonlyArray<MarketplaceItem>>([]);
  const [loading, setLoading] = useState(environmentId !== null);
  const [error, setError] = useState<string | null>(null);

  const refresh = async () => {
    if (environmentId === null) {
      setItems([]);
      setLoading(false);
      return;
    }
    setLoading(true);
    const result = await runAtomCommand(
      registry,
      serverEnvironment.listMarketplace,
      { environmentId, input: {} },
      { label: "marketplace:agent-capabilities", reportFailure: false, reportDefect: true },
    );
    if (result._tag === "Success") {
      setItems(result.value.items);
      setError(null);
    } else {
      const failure = squashAtomCommandFailure(result);
      setError(
        failure instanceof Error
          ? failure.message
          : m(msg("Could not load installed capabilities.")),
      );
    }
    setLoading(false);
  };

  useEffect(() => {
    void refresh();
  }, [environmentId]);

  useEffect(() => {
    const handleUpdate = () => void refresh();
    window.addEventListener("nexus:marketplace-updated", handleUpdate);
    return () => window.removeEventListener("nexus:marketplace-updated", handleUpdate);
  }, [environmentId]);

  return { items, loading, error, refresh };
}
