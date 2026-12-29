import { assert, describe, it } from "@effect/vitest";
import type { ServerProvider } from "@ortres/contracts";
import { USAGE_LIMITS_COMMAND } from "@ortres/shared/usageLimits";
import * as Effect from "effect/Effect";
import * as Stream from "effect/Stream";

import type * as UsageLimitSources from "../usage/UsageLimitSources.ts";
import type * as ProviderInstanceRegistry from "./ProviderInstanceRegistry.ts";
import type * as ProviderRegistry from "./ProviderRegistry.ts";
import {
  type ProviderSnapshotOptions,
  providerSnapshotsForClient,
} from "./providerSnapshotsForClient.ts";

const provider = {
  instanceId: "codex",
  driver: "codex",
  checkedAt: "2026-01-01T00:00:00.000Z",
  models: [],
  slashCommands: [{ name: "review", description: "Review" }],
  skills: [],
  workspaceSnapshots: [{ cwd: "/w", checkedAt: "", slashCommands: [], skills: [] }],
} as unknown as ServerProvider;

const services = {
  providerRegistry: {
    getProviders: Effect.succeed([provider]),
    streamChanges: Stream.empty,
  } as unknown as ProviderRegistry.ProviderRegistry["Service"],
  providerInstances: {
    listInstances: Effect.succeed([{ instanceId: "codex", snapshotForCwd: () => Effect.void }]),
  } as unknown as ProviderInstanceRegistry.ProviderInstanceRegistry["Service"],
  usageLimitSources: {
    streamChanges: Stream.make([{ accounts: [{ driver: "codex" }] }]),
  } as unknown as UsageLimitSources.UsageLimitSources["Service"],
};

const none: ProviderSnapshotOptions = {
  usageLimitsCommand: false,
  workspaceSnapshotsOnDemand: false,
  providerCatalogsOnDemand: false,
  providerCatalogDigests: false,
};

const sent = (options: Partial<ProviderSnapshotOptions>) =>
  providerSnapshotsForClient(services, { ...none, ...options }).pipe(
    Stream.runCollect,
    Effect.map((updates) => updates.at(-1)![0]!),
  );

describe("providerSnapshotsForClient", () => {
  it.effect("sends each subscriber what it asked for", () =>
    Effect.gen(function* () {
      assert.deepEqual(yield* sent({}), provider);

      const command = yield* sent({ usageLimitsCommand: true });
      assert.deepEqual(command.slashCommands.at(-1), USAGE_LIMITS_COMMAND);

      const onDemand = yield* sent({ workspaceSnapshotsOnDemand: true });
      assert.isUndefined(onDemand.workspaceSnapshots);
      assert.deepEqual(onDemand.slashCommands, provider.slashCommands);

      const names = yield* sent({
        workspaceSnapshotsOnDemand: true,
        providerCatalogsOnDemand: true,
      });
      assert.deepEqual(names.slashCommands, [{ name: "review" }]);

      const digests = yield* sent({
        workspaceSnapshotsOnDemand: true,
        providerCatalogsOnDemand: true,
        providerCatalogDigests: true,
      });
      assert.deepEqual(digests.slashCommands, []);
      assert.strictEqual(digests.catalogDigest?.length, 16);
    }),
  );
});
