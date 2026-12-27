import { assert, it } from "@effect/vitest";
import { ProviderInstanceId, ProviderSetupError } from "@ortres/contracts";
import * as ConfigProvider from "effect/ConfigProvider";
import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import * as Semaphore from "effect/Semaphore";
import * as TestClock from "effect/testing/TestClock";

import * as ManagedPolicy from "../policy/ManagedPolicy.ts";
import * as OrtresdInstallation from "./OrtresdInstallation.ts";
import * as OrtresdInstallOwner from "./OrtresdInstallOwner.ts";
import * as OrtresdWriteLeases from "./OrtresdWriteLeases.ts";

const makeInstallation = () => {
  const gate = Semaphore.makeUnsafe(1);
  const changes: Array<string> = [];
  const register = Effect.flatMap(OrtresdInstallation.OrtresdInstallation, (registry) =>
    registry.register({
      plan: (instanceId, operation) =>
        Effect.fail(new ProviderSetupError({ instanceId, operation, detail: "Not managed." })),
      changed: (driver, installed) =>
        Effect.sync(() => void changes.push(`${driver}:${installed}`)),
      whileHeld: (_driver, use) => gate.withPermit(use(["/managed/1.0.0"])),
    }),
  );
  return { register, changes, acquire: gate.withPermit(Effect.succeed("acquired")) };
};

it.effect("a hold reports the leases and blocks new ones until it is given back", () => {
  const installation = makeInstallation();
  return Effect.gen(function* () {
    yield* installation.register;
    const handlers = yield* OrtresdInstallation.makeHandlers;
    assert.deepStrictEqual(yield* handlers.providerInstallHold({ leaseId: "a", driver: "codex" }), {
      leased: ["/managed/1.0.0"],
    });
    const acquire = yield* Effect.forkChild(installation.acquire);
    yield* Effect.yieldNow;
    assert.isUndefined(acquire.pollUnsafe());
    assert.isTrue(yield* handlers.providerInstallHoldRenew({ leaseId: "a" }));
    yield* handlers.providerInstallHoldRelease({ leaseId: "a" });
    assert.strictEqual(yield* Fiber.join(acquire), "acquired");
  }).pipe(Effect.provide(OrtresdInstallation.layer));
});

it.effect("a hold that is not renewed lapses and frees the gate", () => {
  const installation = makeInstallation();
  return Effect.gen(function* () {
    yield* installation.register;
    const handlers = yield* OrtresdInstallation.makeHandlers;
    yield* handlers.providerInstallHold({ leaseId: "a", driver: "antigravity" });
    yield* TestClock.adjust(OrtresdWriteLeases.LEASE_TTL);
    assert.isFalse(yield* handlers.providerInstallHoldRenew({ leaseId: "a" }));
    assert.strictEqual(yield* installation.acquire, "acquired");
  }).pipe(Effect.provide(OrtresdInstallation.layer));
});

it.effect("answers a refused plan with the encoded error, and takes up a change", () => {
  const installation = makeInstallation();
  return Effect.gen(function* () {
    yield* installation.register;
    const handlers = yield* OrtresdInstallation.makeHandlers;
    const instanceId = ProviderInstanceId.make("codex");
    assert.deepStrictEqual(
      yield* handlers.providerInstallPlan({ instanceId, operation: "install" }),
      {
        refused: {
          _tag: "ProviderSetupError",
          instanceId,
          operation: "install",
          detail: "Not managed.",
        },
      },
    );
    yield* handlers.providerInstallChanged({ driver: "codex", installed: true });
    yield* Effect.yieldNow;
    assert.deepStrictEqual(installation.changes, ["codex:true"]);
  }).pipe(Effect.provide(OrtresdInstallation.layer));
});

it.effect.each([
  { ortresd: true, policy: undefined, owns: true },
  { ortresd: true, policy: { schemaVersion: 1 as const, organization: "Example" }, owns: false },
  { ortresd: false, policy: undefined, owns: false },
])("ortresd owns installs: %j", ({ ortresd, policy, owns }) =>
  Effect.gen(function* () {
    assert.strictEqual(yield* OrtresdInstallOwner.ortresdOwnsInstalls, owns);
  }).pipe(
    Effect.provide(ManagedPolicy.layerTest(policy)),
    Effect.provide(
      ConfigProvider.layer(
        ConfigProvider.fromEnv({
          env: ortresd
            ? { ORTRES_ORTRESD_URL: "ws://127.0.0.1:1", ORTRES_SIDECAR_SECRET: "secret" }
            : {},
        }),
      ),
    ),
  ),
);
