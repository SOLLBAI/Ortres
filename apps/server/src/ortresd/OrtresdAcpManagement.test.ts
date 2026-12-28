import { assert, it } from "@effect/vitest";
import {
  AcpRegistryOperationError,
  ProviderDriverKind,
  ProviderInstanceId,
} from "@ortres/contracts";
import * as AcpRegistryRuntimeCoordinator from "@ortres/provider-acp-registry/server/AcpRegistryRuntimeCoordinator";
import type { ProviderInstance } from "@ortres/provider-core/server/driver";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Fiber from "effect/Fiber";
import * as Layer from "effect/Layer";
import * as TestClock from "effect/testing/TestClock";

import * as ProviderSessionManager from "../orchestration-v2/ProviderSessionManager.ts";
import * as ProviderInstanceRegistry from "../provider/ProviderInstanceRegistry.ts";
import * as ProviderRegistry from "../provider/ProviderRegistry.ts";
import * as OrtresdAcpManagement from "./OrtresdAcpManagement.ts";
import * as OrtresdWriteLeases from "./OrtresdWriteLeases.ts";

const instanceId = ProviderInstanceId.make("agent");
const action = { elicitationId: "sign-in", url: "https://sign-in.example/", message: "Sign in" };

const makeHost = () => {
  const events: Array<string> = [];
  const instance = {
    driverKind: ProviderDriverKind.make("acpRegistry"),
    snapshot: {
      getSnapshot: Effect.succeed({
        nativeSessions: { canList: true, canDelete: false },
        auth: { canLogout: true },
      }),
    },
    acpSessionManagement: {
      agent: (cwd: string) =>
        cwd === "/missing"
          ? Effect.fail(
              new AcpRegistryOperationError({ reason: "runner_unavailable", message: "No runner" }),
            )
          : Effect.acquireRelease(
              Effect.sync(() => {
                events.push("made");
                return {
                  spawn: {
                    command: "agent",
                    args: ["acp"],
                    cwd,
                    env: { KEY: "v", GONE: undefined },
                  },
                  authMethodId: "key",
                };
              }),
              () => Effect.sync(() => events.push("removed")),
            ),
      providersChanged: Effect.sync(() => {
        events.push("changed");
      }),
    },
  } as unknown as ProviderInstance;
  const layer = OrtresdAcpManagement.layerRegister.pipe(
    Layer.provideMerge(OrtresdAcpManagement.layer),
    Layer.provideMerge(AcpRegistryRuntimeCoordinator.layer),
    Layer.provide(
      Layer.mergeAll(
        Layer.mock(ProviderInstanceRegistry.ProviderInstanceRegistry)({
          getInstance: (id) => Effect.succeed(id === instanceId ? instance : undefined),
        }),
        Layer.mock(ProviderSessionManager.ProviderSessionManagerV2)({
          closeInstance: () => Effect.sync(() => void events.push("sessions closed")),
        }),
        Layer.mock(ProviderRegistry.ProviderRegistry)({
          refreshInstance: () => Effect.sync(() => events.push("refreshed")).pipe(Effect.as([])),
        }),
      ),
    ),
  );
  return { events, layer };
};

it.effect("dies until the provider instances are registered, so ortresd hands the work back", () =>
  Effect.gen(function* () {
    const handlers = yield* OrtresdAcpManagement.makeHandlers;
    for (const asked of [
      handlers.acpManagementInstance({ instanceId }),
      handlers.acpManagementOpen({ operationId: "a", instanceId, cwd: "/work" }),
      handlers.acpManagementDeleteLease({ leaseId: "a" }),
    ]) {
      assert.isTrue(Exit.isFailure(yield* Effect.exit(asked)));
    }
  }).pipe(Effect.provide(OrtresdAcpManagement.layer)),
);

it.effect("tells what the last probe found, or why there is no such agent", () => {
  const host = makeHost();
  return Effect.gen(function* () {
    const handlers = yield* OrtresdAcpManagement.makeHandlers;
    assert.deepStrictEqual(yield* handlers.acpManagementInstance({ instanceId }), {
      driver: ProviderDriverKind.make("acpRegistry"),
      canList: true,
      canDelete: false,
      configurableProviders: false,
      canLogout: true,
    });
    assert.deepStrictEqual(yield* handlers.acpManagementInstance({ instanceId: "nobody" }), {
      refused: {
        _tag: "AcpRegistryOperationError",
        reason: "instance_not_found",
        message: "Provider instance nobody was not found.",
      },
    });
  }).pipe(Effect.provide(host.layer));
});

it.effect("keeps what an agent needs until its operation closes", () => {
  const host = makeHost();
  return Effect.gen(function* () {
    const handlers = yield* OrtresdAcpManagement.makeHandlers;
    const open = { operationId: "a", instanceId, cwd: "/work" };
    assert.deepStrictEqual(yield* handlers.acpManagementOpen(open), {
      spawn: { command: "agent", args: ["acp"], cwd: "/work", env: { KEY: "v" } },
      authMethodId: "key",
    });
    assert.isTrue(Exit.isFailure(yield* Effect.exit(handlers.acpManagementOpen(open))));
    assert.deepStrictEqual(host.events, ["made"]);
    yield* handlers.acpManagementClose({ operationId: "a" });
    yield* Effect.yieldNow;
    assert.deepStrictEqual(host.events, ["made", "removed"]);

    // The close of the second never comes.
    yield* handlers.acpManagementOpen(open);
    yield* TestClock.adjust(OrtresdAcpManagement.OPERATION_TTL);
    assert.deepStrictEqual(host.events, ["made", "removed", "made", "removed"]);

    assert.deepStrictEqual(
      yield* handlers.acpManagementOpen({ operationId: "b", instanceId, cwd: "/missing" }),
      {
        refused: {
          _tag: "AcpRegistryOperationError",
          reason: "runner_unavailable",
          message: "No runner",
        },
      },
    );
  }).pipe(Effect.provide(host.layer));
});

it.effect("asks the user about a sign-in page only while the operation runs", () => {
  const host = makeHost();
  return Effect.gen(function* () {
    const handlers = yield* OrtresdAcpManagement.makeHandlers;
    const coordinator = yield* AcpRegistryRuntimeCoordinator.AcpRegistryRuntimeCoordinator;
    const ask = { operationId: "a", instanceId, action };
    assert.isFalse(yield* handlers.acpManagementUrlAuth(ask));

    yield* handlers.acpManagementOpen({ operationId: "a", instanceId, cwd: "/work" });
    const accepted = yield* Effect.forkChild(handlers.acpManagementUrlAuth(ask));
    yield* Effect.yieldNow;
    assert.isTrue(
      yield* coordinator.acceptUrlAuthentication({ instanceId, elicitationId: "sign-in" }),
    );
    assert.isTrue(yield* Fiber.join(accepted));

    const abandoned = yield* Effect.forkChild(handlers.acpManagementUrlAuth(ask));
    yield* Effect.yieldNow;
    yield* handlers.acpManagementClose({ operationId: "a" });
    assert.isFalse(yield* Fiber.join(abandoned));
    assert.isTrue((yield* coordinator.getUrlAuthAction(instanceId))._tag === "None");
  }).pipe(Effect.provide(host.layer));
});

it.effect("stops live sessions before a change, and probes again after it", () => {
  const host = makeHost();
  return Effect.gen(function* () {
    const handlers = yield* OrtresdAcpManagement.makeHandlers;
    yield* handlers.acpManagementCloseSessions({ instanceId });
    yield* handlers.acpManagementConfigured({ instanceId });
    assert.deepStrictEqual(host.events, ["sessions closed", "changed", "refreshed"]);
    yield* handlers.acpManagementRefresh({ instanceId });
    assert.strictEqual(host.events.length, 4);
    assert.strictEqual(host.events[3], "refreshed");
  }).pipe(Effect.provide(host.layer));
});

it.effect(
  "a delete lease holds the session mutation permit until it is given back or lapses",
  () => {
    const host = makeHost();
    return Effect.gen(function* () {
      const handlers = yield* OrtresdAcpManagement.makeHandlers;
      const coordinator = yield* AcpRegistryRuntimeCoordinator.AcpRegistryRuntimeCoordinator;
      yield* handlers.acpManagementDeleteLease({ leaseId: "a" });
      const importing = yield* Effect.forkChild(
        coordinator.withSessionMutation(Effect.succeed("imported")),
      );
      yield* Effect.yieldNow;
      assert.isUndefined(importing.pollUnsafe());
      assert.isTrue(yield* handlers.acpManagementDeleteLeaseRenew({ leaseId: "a" }));
      yield* handlers.acpManagementDeleteLeaseRelease({ leaseId: "a" });
      assert.strictEqual(yield* Fiber.join(importing), "imported");

      yield* handlers.acpManagementDeleteLease({ leaseId: "b" });
      yield* TestClock.adjust(OrtresdWriteLeases.LEASE_TTL);
      assert.isFalse(yield* handlers.acpManagementDeleteLeaseRenew({ leaseId: "b" }));
      assert.strictEqual(yield* coordinator.withSessionMutation(Effect.succeed("free")), "free");
    }).pipe(Effect.provide(host.layer));
  },
);
