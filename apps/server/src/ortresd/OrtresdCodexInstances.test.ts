import { assert, it } from "@effect/vitest";
import { ProviderInstanceId, ProviderSetupError } from "@ortres/contracts";
import type { ProviderUsageLimitsReport } from "@ortres/provider-core/server/snapshot";
import * as Effect from "effect/Effect";
import * as TestClock from "effect/testing/TestClock";

import * as OrtresdCodexInstances from "./OrtresdCodexInstances.ts";
import * as OrtresdWriteLeases from "./OrtresdWriteLeases.ts";

const providerInstanceId = ProviderInstanceId.make("codex");

/** Counts the runtimes in use. `other` is an instance without a managed runtime. */
const makeHost = () => {
  const seen = { leased: 0, reports: [] as Array<readonly [string, ProviderUsageLimitsReport]> };
  const register = Effect.flatMap(OrtresdCodexInstances.OrtresdCodexInstances, (registry) =>
    registry.register({
      runtime: (instanceId) =>
        instanceId === providerInstanceId
          ? Effect.acquireRelease(
              Effect.sync(() => {
                seen.leased += 1;
                return {
                  binaryPath: "/managed/codex",
                  homePath: "/managed/home",
                  launchArgs: "-c managed=true",
                  environment: { CODEX_HOME: "/managed/home", UNSET: undefined },
                  revision: "profile-1",
                };
              }),
              () => Effect.sync(() => void (seen.leased -= 1)),
            )
          : Effect.fail(
              new ProviderSetupError({
                instanceId,
                operation: "runtime",
                detail: "Sign in first.",
                cause: "not for ortresd",
              }),
            ),
      compatibility: (version) =>
        Effect.succeed(
          version === "0.1.0"
            ? {
                status: "broken" as const,
                message: null,
                recommendedVersion: null,
                recommendedRange: null,
              }
            : undefined,
        ),
      applyUsageLimits: (instanceId, report) =>
        Effect.sync(() => void seen.reports.push([instanceId, report])),
      gateway: (_instanceId, protocol) =>
        Effect.succeed({ managed: false as const, reason: `No ${protocol}.`, local: true }),
    }),
  );
  return { seen, register };
};

const run = <A, E>(
  test: (
    ask: (request: object) => Effect.Effect<unknown>,
    seen: ReturnType<typeof makeHost>["seen"],
  ) => Effect.Effect<A, E>,
) => {
  const { seen, register } = makeHost();
  return Effect.gen(function* () {
    yield* register;
    const handlers = yield* OrtresdCodexInstances.makeHandlers;
    return yield* test(handlers.orchestrationCodex, seen);
  }).pipe(Effect.provide(OrtresdCodexInstances.layer));
};

it.effect("keeps a managed runtime leased until ortresd gives it back", () =>
  run((ask, seen) =>
    Effect.gen(function* () {
      assert.deepStrictEqual(yield* ask({ op: "runtime", leaseId: "a", providerInstanceId }), {
        runtime: {
          binaryPath: "/managed/codex",
          homePath: "/managed/home",
          launchArgs: "-c managed=true",
          environment: { CODEX_HOME: "/managed/home" },
          revision: "profile-1",
        },
      });
      yield* ask({ op: "runtime", leaseId: "b", providerInstanceId });
      assert.strictEqual(seen.leased, 2);
      assert.isTrue(yield* ask({ op: "runtimeRenew", leaseId: "a" }));
      yield* ask({ op: "runtimeRelease", leaseId: "a" });
      assert.strictEqual(seen.leased, 1);
      // An ortresd that is gone renews nothing.
      yield* TestClock.adjust(OrtresdWriteLeases.LEASE_TTL);
      assert.strictEqual(seen.leased, 0);
      assert.isFalse(yield* ask({ op: "runtimeRenew", leaseId: "b" }));
    }),
  ),
);

it.effect("says why there is no runtime, and leases nothing", () =>
  run((ask, seen) =>
    Effect.gen(function* () {
      const request = { op: "runtime", leaseId: "a", providerInstanceId: "other" };
      assert.deepStrictEqual(yield* ask(request), {
        refused: { instanceId: "other", operation: "runtime", detail: "Sign in first." },
      });
      assert.strictEqual(seen.leased, 0);
      assert.isFalse(yield* ask({ op: "runtimeRenew", leaseId: "a" }));
    }),
  ),
);

it.effect("answers for the version, the gateway and the usage limits", () =>
  run((ask, seen) =>
    Effect.gen(function* () {
      assert.deepStrictEqual(yield* ask({ op: "compatibility", version: "0.1.0" }), {
        advisory: {
          status: "broken",
          message: null,
          recommendedVersion: null,
          recommendedRange: null,
        },
      });
      assert.deepStrictEqual(yield* ask({ op: "compatibility", version: "1.0.0" }), {
        advisory: null,
      });
      assert.deepStrictEqual(
        yield* ask({ op: "gateway", providerInstanceId, protocol: "chat-completions" }),
        { resolution: { managed: false, reason: "No chat-completions.", local: true } },
      );
      const report = {
        checkedAt: "2026-04-10T00:05:00.000Z",
        complete: true,
        windows: [{ id: "seven_day", kind: "weekly" as const, label: "Weekly", usedPercent: 25 }],
      };
      yield* ask({ op: "usageLimits", providerInstanceId, report });
      assert.deepStrictEqual(seen.reports, [["codex", report]]);
    }),
  ),
);
