import { assert, it } from "@effect/vitest";
import * as AcpRegistrySupport from "@ortres/provider-acp-registry/server/AcpRegistrySupport";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Fiber from "effect/Fiber";
import * as Layer from "effect/Layer";
import * as Semaphore from "effect/Semaphore";
import * as TestClock from "effect/testing/TestClock";

import * as OrtresdAcpRegistry from "./OrtresdAcpRegistry.ts";
import * as OrtresdWriteLeases from "./OrtresdWriteLeases.ts";

const makeCatalog = () => {
  const permit = Semaphore.makeUnsafe(1);
  const reserved: Array<string> = [];
  const layer = Layer.mock(AcpRegistrySupport.AcpRegistryCatalog)({
    searchHost: ({ reloadIndex }) =>
      Effect.succeed({
        platform: "linux",
        architecture: "x64",
        packageManagers: reloadIndex ? ["npm"] : [],
      }),
    whileUninstallable: (agentId, remove) =>
      agentId === "referenced"
        ? Effect.succeedNone
        : permit.withPermit(Effect.asSome(remove(agentId))),
    whileInstalling: (agentId, install, installedBinary) =>
      permit.withPermit(
        install.pipe(
          Effect.ensuring(
            Effect.sync(() => {
              if (installedBinary()) reserved.push(agentId);
            }),
          ),
        ),
      ),
  });
  return { layer, reserved, prepare: permit.withPermit(Effect.succeed("prepared")) };
};

const registered = (catalog: Layer.Layer<AcpRegistrySupport.AcpRegistryCatalog>) =>
  OrtresdAcpRegistry.layerRegister.pipe(
    Layer.provideMerge(OrtresdAcpRegistry.layer),
    Layer.provide(catalog),
  );

it.effect("dies until the catalog is registered, so ortresd hands the request back", () =>
  Effect.gen(function* () {
    const handlers = yield* OrtresdAcpRegistry.makeHandlers;
    const search = yield* Effect.exit(handlers.acpRegistrySearchHost({ reloadIndex: false }));
    assert.isTrue(Exit.isFailure(search));
    const lease = yield* Effect.exit(
      handlers.acpRegistryUninstallLease({ leaseId: "a", agentId: "free" }),
    );
    assert.isTrue(Exit.isFailure(lease));
  }).pipe(Effect.provide(OrtresdAcpRegistry.layer)),
);

it.effect("a lease keeps the agent from being prepared until it is given back", () => {
  const catalog = makeCatalog();
  return Effect.gen(function* () {
    const handlers = yield* OrtresdAcpRegistry.makeHandlers;
    yield* handlers.acpRegistryUninstallLease({ leaseId: "a", agentId: "free" });
    const prepare = yield* Effect.forkChild(catalog.prepare);
    yield* Effect.yieldNow;
    assert.isUndefined(prepare.pollUnsafe());
    assert.isTrue(yield* handlers.acpRegistryUninstallLeaseRenew({ leaseId: "a" }));
    yield* handlers.acpRegistryUninstallLeaseRelease({ leaseId: "a" });
    assert.strictEqual(yield* Fiber.join(prepare), "prepared");
    assert.isFalse(yield* handlers.acpRegistryUninstallLeaseRenew({ leaseId: "a" }));
  }).pipe(Effect.provide(registered(catalog.layer)));
});

it.effect("refuses a lease on an agent in use, and one not renewed lapses", () => {
  const catalog = makeCatalog();
  return Effect.gen(function* () {
    const handlers = yield* OrtresdAcpRegistry.makeHandlers;
    const refused = yield* Effect.exit(
      handlers.acpRegistryUninstallLease({ leaseId: "a", agentId: "referenced" }),
    );
    assert.isTrue(Exit.isFailure(refused));
    yield* handlers.acpRegistryUninstallLease({ leaseId: "b", agentId: "free" });
    yield* TestClock.adjust(OrtresdWriteLeases.LEASE_TTL);
    assert.isFalse(yield* handlers.acpRegistryUninstallLeaseRenew({ leaseId: "b" }));
    assert.strictEqual(yield* catalog.prepare, "prepared");
  }).pipe(Effect.provide(registered(catalog.layer)));
});

it.effect(
  "a prepare lease holds the install permit and reserves only a binary it installed",
  () => {
    const catalog = makeCatalog();
    return Effect.gen(function* () {
      const handlers = yield* OrtresdAcpRegistry.makeHandlers;
      yield* handlers.acpRegistryPrepareLease({ leaseId: "a", agentId: "referenced" });
      const prepare = yield* Effect.forkChild(catalog.prepare);
      yield* Effect.yieldNow;
      assert.isUndefined(prepare.pollUnsafe());
      assert.isTrue(yield* handlers.acpRegistryPrepareLeaseRenew({ leaseId: "a" }));
      yield* handlers.acpRegistryPrepareLeaseRelease({ leaseId: "a" });
      assert.strictEqual(yield* Fiber.join(prepare), "prepared");
      assert.deepStrictEqual(catalog.reserved, []);

      yield* handlers.acpRegistryPrepareLease({ leaseId: "b", agentId: "free" });
      yield* handlers.acpRegistryPrepareLeaseRelease({ leaseId: "b", preparedAgentId: "free" });
      assert.deepStrictEqual(catalog.reserved, ["free"]);
    }).pipe(Effect.provide(registered(catalog.layer)));
  },
);

it.effect("a prepare lease ortresd stops renewing lapses without a reservation", () => {
  const catalog = makeCatalog();
  return Effect.gen(function* () {
    const handlers = yield* OrtresdAcpRegistry.makeHandlers;
    yield* handlers.acpRegistryPrepareLease({ leaseId: "a", agentId: "free" });
    yield* TestClock.adjust(OrtresdWriteLeases.LEASE_TTL);
    assert.isFalse(yield* handlers.acpRegistryPrepareLeaseRenew({ leaseId: "a" }));
    assert.strictEqual(yield* catalog.prepare, "prepared");

    yield* handlers.acpRegistryPrepareLeaseRelease({ leaseId: "a", preparedAgentId: "free" });
    yield* handlers.acpRegistryPrepareLease({ leaseId: "b", agentId: "free" });
    yield* handlers.acpRegistryPrepareLeaseRelease({ leaseId: "b" });
    assert.deepStrictEqual(catalog.reserved, []);
  }).pipe(Effect.provide(registered(catalog.layer)));
});

it.effect("tells ortresd what the catalog knows of this host", () => {
  const catalog = makeCatalog();
  return Effect.gen(function* () {
    const handlers = yield* OrtresdAcpRegistry.makeHandlers;
    assert.deepStrictEqual(yield* handlers.acpRegistrySearchHost({ reloadIndex: true }), {
      platform: "linux",
      architecture: "x64",
      packageManagers: ["npm"],
    });
  }).pipe(Effect.provide(registered(catalog.layer)));
});
