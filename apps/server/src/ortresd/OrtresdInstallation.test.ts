import { assert, it } from "@effect/vitest";
import { ProviderInstanceId, ProviderSetupError } from "@ortres/contracts";
import * as ConfigProvider from "effect/ConfigProvider";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import * as Layer from "effect/Layer";
import * as Semaphore from "effect/Semaphore";
import * as TestClock from "effect/testing/TestClock";

import * as ProviderInstallationGate from "../provider/ProviderInstallationGate.ts";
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
      execute: (_instanceId, effect) => effect,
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

const registerGate = Effect.gen(function* () {
  const registry = yield* OrtresdInstallation.OrtresdInstallation;
  const gate = yield* ProviderInstallationGate.ProviderInstallationGate;
  yield* registry.register({
    execute: gate.execute,
    plan: () => Effect.die("unused"),
    changed: () => Effect.die("unused"),
    whileHeld: () => Effect.die("unused"),
  });
  return { gate, handlers: yield* OrtresdInstallation.makeHandlers };
});
const layerGate = Layer.merge(OrtresdInstallation.layer, ProviderInstallationGate.layer);
const claude = ProviderInstanceId.make("claudeAgent");

it.effect("an update waits for a session that ortresd starts, and only for its instance", () =>
  Effect.gen(function* () {
    const { gate, handlers } = yield* registerGate;
    const other = ProviderInstanceId.make("other");
    yield* handlers.providerExecutionHold({ leaseId: "a", providerInstanceId: claude });
    assert.strictEqual(yield* gate.update([other], Effect.succeed("updated")), "updated");
    const update = yield* Effect.forkChild(gate.update([claude], Effect.succeed("updated")));
    yield* Effect.yieldNow;
    assert.isUndefined(update.pollUnsafe());
    yield* handlers.providerExecutionHoldRelease({ leaseId: "a" });
    assert.strictEqual(yield* Fiber.join(update), "updated");
  }).pipe(Effect.provide(layerGate)),
);

it.effect("a session waits for a running update past the usual time for a lease", () =>
  Effect.gen(function* () {
    const { gate, handlers } = yield* registerGate;
    const finish = yield* Deferred.make<void>();
    const update = yield* Effect.forkChild(gate.update([claude], Deferred.await(finish)));
    yield* Effect.yieldNow;
    const hold = yield* Effect.forkChild(
      handlers.providerExecutionHold({ leaseId: "a", providerInstanceId: claude }),
    );
    yield* TestClock.adjust("5 minutes");
    assert.isUndefined(hold.pollUnsafe());
    assert.isUndefined(update.pollUnsafe());
    yield* Deferred.succeed(finish, undefined);
    yield* Fiber.join(hold);
    assert.isTrue(yield* handlers.providerExecutionHoldRenew({ leaseId: "a" }));
    // An ortresd that ended gives nothing back.
    yield* TestClock.adjust(OrtresdWriteLeases.LEASE_TTL);
    assert.strictEqual(yield* gate.update([claude], Effect.succeed("updated")), "updated");
  }).pipe(Effect.provide(layerGate)),
);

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
    Effect.provide(
      ManagedPolicy.layerTest(policy).pipe(
        Layer.provideMerge(
          ConfigProvider.layer(
            ConfigProvider.fromEnv({
              env: ortresd
                ? { ORTRES_ORTRESD_URL: "ws://127.0.0.1:1", ORTRES_SIDECAR_SECRET: "secret" }
                : {},
            }),
          ),
        ),
      ),
    ),
  ),
);
