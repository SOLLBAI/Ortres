import type { ProviderInstanceId } from "@t3tools/contracts";

/** The most models a picker's pinned "Frequently used" section shows. */
const FREQUENT_MODEL_LIMIT = 5;

export interface ModelUsageTally {
  readonly provider: ProviderInstanceId;
  readonly model: string;
  readonly count: number;
  readonly lastUsedAt: number;
}

/**
 * The pinned "Frequently used" order for one harness: models with history that the harness
 * still offers, ranked by how often they were picked, with the most recent pick breaking ties.
 * Filtering by provider keeps one harness's tally out of another's section.
 */
export function rankFrequentlyUsedModels(input: {
  readonly usage: ReadonlyArray<ModelUsageTally>;
  readonly provider: ProviderInstanceId;
  /** Slugs currently available and configured for this harness. */
  readonly availableSlugs: ReadonlySet<string>;
  readonly limit?: number;
  /** Slugs the picker hides or disables, which must not surface even with history. */
  readonly excludedSlugs?: ReadonlySet<string>;
}): ReadonlyArray<string> {
  const limit = input.limit ?? FREQUENT_MODEL_LIMIT;
  if (limit <= 0) return [];
  return input.usage
    .filter(
      (entry) =>
        entry.provider === input.provider &&
        entry.count > 0 &&
        input.availableSlugs.has(entry.model) &&
        !input.excludedSlugs?.has(entry.model),
    )
    .sort((left, right) => right.count - left.count || right.lastUsedAt - left.lastUsedAt)
    .slice(0, limit)
    .map((entry) => entry.model);
}
