import { UsageSummaryInput } from "@ortres/contracts";
import { collectLocalUsageModels } from "@ortres/shared/usageMerge";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Schema from "effect/Schema";

import * as InferenceServerRegistry from "../inference/InferenceServerRegistry.ts";
import * as ProviderRegistry from "../provider/ProviderRegistry.ts";
import * as UsageService from "../usage/UsageService.ts";

/** What ortresd needs from this server before it scans usage itself. */
export interface UsageSummaryPlan {
  /** `UsageService.claimColdScan`: ortresd hands the request back unless this is true. */
  readonly cold: boolean;
  /** `collectLocalUsageModels`, as `server.getUsageSummary` passes it in ws.ts. */
  readonly localModels: ReadonlyArray<string>;
}

export type UsageSummaryPlanner = (input: UsageSummaryInput) => Effect.Effect<UsageSummaryPlan>;

/**
 * The usage service and the live provider registry are built above `layerVcs`, where ortresd's
 * requests are served. `layerVcs` provides this registry empty and `layerRegister`, next to the
 * runtime, fills it. Until then a plan dies, so ortresd hands the summary back.
 */
export class OrtresdUsagePlan extends Context.Service<
  OrtresdUsagePlan,
  {
    readonly register: (planner: UsageSummaryPlanner) => Effect.Effect<void>;
    /** Dies while no planner is registered. */
    readonly plan: UsageSummaryPlanner;
  }
>()("ortres/ortresd/OrtresdUsagePlan") {}

export const layer = Layer.sync(OrtresdUsagePlan, () => {
  let registered: UsageSummaryPlanner | null = null;
  return {
    register: Effect.fn("OrtresdUsagePlan.register")(function* (planner: UsageSummaryPlanner) {
      yield* Effect.sync(() => {
        registered = planner;
      });
    }),
    plan: Effect.fn("OrtresdUsagePlan.plan")(function* (input: UsageSummaryInput) {
      if (registered === null) return yield* Effect.die("No usage planner is registered yet");
      return yield* registered(input);
    }),
  };
});

/** Registers the planner over the server's usage service and provider registries. */
export const layerRegister = Layer.effectDiscard(
  Effect.gen(function* () {
    const registry = yield* OrtresdUsagePlan;
    const usage = yield* UsageService.UsageService;
    const providers = yield* ProviderRegistry.ProviderRegistry;
    const inferenceServers = yield* InferenceServerRegistry.InferenceServerRegistry;
    yield* registry.register((input) =>
      Effect.all([providers.getProviders, inferenceServers.current]).pipe(
        Effect.flatMap(([providerList, servers]) => {
          const localModels = collectLocalUsageModels(providerList, servers);
          return usage
            .claimColdScan(input, localModels)
            .pipe(Effect.map((cold) => ({ cold, localModels: [...localModels].sort() })));
        }),
      ),
    );
  }),
);

const decodeInput = Schema.decodeUnknownEffect(UsageSummaryInput);

/** `usageSummaryPlan`, for ortresd's `server.getUsageSummary`. */
export const makeHandlers = Effect.gen(function* () {
  const registry = yield* OrtresdUsagePlan;
  return {
    usageSummaryPlan: (payload: unknown) =>
      decodeInput(payload).pipe(Effect.orDie, Effect.flatMap(registry.plan)),
  };
});
