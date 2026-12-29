import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, it } from "@effect/vitest";
import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import * as Layer from "effect/Layer";

import { withPinnedRuntimeInstallLock } from "../cloud/pinnedRuntime.ts";
import * as ServiceLauncherClient from "../cloud/serviceLauncherClient.ts";
import * as ServerConfig from "../config.ts";
import * as ManagedPolicy from "../policy/ManagedPolicy.ts";
import * as DesktopHostChannel from "../resourceMonitor/DesktopHostChannel.ts";
import * as OrtresdSelfUpdate from "./OrtresdSelfUpdate.ts";

const layerConfig = ServerConfig.layerTest(process.cwd(), { prefix: "ortresd-self-update-" }).pipe(
  Layer.provideMerge(NodeServices.layer),
);

const handlersWith = (
  requestUpdate: ServiceLauncherClient.ServiceLauncherClient["Service"]["requestUpdate"],
  desktop: Partial<DesktopHostChannel.DesktopHostChannel["Service"]> = {},
) =>
  OrtresdSelfUpdate.makeHandlers.pipe(
    Effect.provide(
      Layer.mergeAll(
        layerConfig,
        ManagedPolicy.layerTest(),
        DesktopHostChannel.layerTest(desktop),
        Layer.succeed(ServiceLauncherClient.ServiceLauncherClient, {
          managed: true,
          protocol: 3,
          requestUpdate,
          prepareTrial: () => Effect.die("unused"),
        }),
      ),
    ),
  );

const request = { targetVersion: "1.1.0", dbPath: "/db.sqlite" };

it.effect("passes the launcher's answer and its errors on as they came", () =>
  Effect.gen(function* () {
    const accepting = yield* handlersWith(({ targetVersion, dbPath }) =>
      Effect.succeed(`${targetVersion} ${dbPath}`),
    );
    assert.strictEqual((yield* accepting.selfUpdateFacts()).launcherProtocol, 3);
    assert.deepStrictEqual(yield* accepting.selfUpdateRequestLauncher(request), {
      updateId: "1.1.0 /db.sqlite",
    });

    const reason = "Another server update is already pending.";
    const rejecting = yield* handlersWith(({ targetVersion }) =>
      Effect.fail(
        new ServiceLauncherClient.ServiceLauncherRejectedError({ targetVersion, reason }),
      ),
    );
    assert.deepStrictEqual(yield* rejecting.selfUpdateRequestLauncher(request), {
      reason,
      cause: { name: "ServiceLauncherRejectedError", message: reason },
    });

    const gone = yield* handlersWith(() =>
      Effect.fail(new ServiceLauncherClient.ServiceLauncherClientError({ operation: "timeout" })),
    );
    assert.deepStrictEqual(yield* gone.selfUpdateRequestLauncher(request), {
      cause: {
        name: "ServiceLauncherClientError",
        message: "The service launcher did not respond within 30 seconds.",
      },
    });
  }).pipe(Effect.scoped),
);

it.effect("sends the desktop app what ortresd asks for", () =>
  Effect.gen(function* () {
    const sent: Array<unknown> = [];
    const send = (...message: ReadonlyArray<unknown>) => Effect.sync(() => void sent.push(message));
    const handlers = yield* handlersWith(() => Effect.die("unused"), {
      requestDesktopUpdate: (id, trackSwitch) => send("request", id, trackSwitch),
      commitDesktopUpdate: (id) => send("commit", id),
      cancelDesktopUpdate: () =>
        Effect.fail(new DesktopHostChannel.DesktopHostControlStalled({ fd: 5, remainingBytes: 2 })),
    });
    const trackSwitch = { channel: "nightly", targetVersion: "1.1.0" };
    const control = handlers.selfUpdateDesktopControl;
    assert.deepStrictEqual(
      yield* control({ operation: "request", requestId: "a", trackSwitch }),
      {},
    );
    assert.deepStrictEqual(yield* control({ operation: "commit", requestId: "a" }), {});
    assert.deepStrictEqual(sent, [
      ["request", "a", trackSwitch],
      ["commit", "a"],
    ]);
    assert.deepStrictEqual(yield* control({ operation: "cancel", requestId: "a" }), {
      cause: {
        name: "DesktopHostControlStalled",
        message: "Desktop host channel control stalled on fd 5 with 2 bytes remaining.",
      },
    });
  }).pipe(Effect.scoped),
);

it.effect("keeps this server's prune away while ortresd installs", () =>
  Effect.gen(function* () {
    const handlers = yield* handlersWith(() => Effect.die("unused"));
    yield* handlers.selfUpdateInstallHold({ leaseId: "a" });
    const prune = yield* Effect.forkChild(withPinnedRuntimeInstallLock(Effect.succeed("pruned")));
    yield* Effect.yieldNow;
    assert.isUndefined(prune.pollUnsafe());
    assert.isTrue(yield* handlers.selfUpdateInstallHoldRenew({ leaseId: "a" }));
    yield* handlers.selfUpdateInstallHoldRelease({ leaseId: "a" });
    assert.strictEqual(yield* Fiber.join(prune), "pruned");
  }).pipe(Effect.scoped),
);
