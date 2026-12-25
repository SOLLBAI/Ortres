import { assert, it } from "@effect/vitest";
import {
  AuthSessionId,
  DEFAULT_SERVER_SETTINGS,
  type ClientActivityReportInput,
  type HostPowerSnapshot,
  RpcClientId,
  type ServerSettings as Settings,
} from "@ortres/contracts";
import * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import * as Layer from "effect/Layer";
import * as PubSub from "effect/PubSub";
import * as Queue from "effect/Queue";
import * as Ref from "effect/Ref";
import * as Stream from "effect/Stream";
import { RpcTest } from "effect/rpc";
import * as TestClock from "effect/testing/TestClock";

import * as BackgroundPolicy from "../background/BackgroundPolicy.ts";
import * as HostPowerMonitor from "../background/HostPowerMonitor.ts";
import * as ServerSettings from "../serverSettings.ts";
import * as OrtresdBackgroundPolicy from "./OrtresdBackgroundPolicy.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";
import * as OrtresdInternalTestkit from "./OrtresdInternalTestkit.ts";

const NOW = DateTime.makeUnsafe("2026-05-13T00:00:00.000Z");
const session = AuthSessionId.make("session-1");
const rpcClient = RpcClientId.make(3);
const scope = { type: "vcs-status", cwd: "/repo" } as const;
const report: ClientActivityReportInput = {
  clientId: "client-1",
  clientKind: "web",
  visible: true,
  focused: true,
  recentlyInteracted: true,
  scopes: [scope],
  observedAt: NOW,
};
const hostPower = (overrides: Partial<HostPowerSnapshot> = {}): HostPowerSnapshot => ({
  source: "electron-main",
  idle: "false",
  idleSeconds: 0,
  locked: "false",
  suspended: false,
  onBattery: "false",
  lowPowerMode: "false",
  thermalState: "nominal",
  stale: false,
  updatedAt: NOW,
  ...overrides,
});

type Client = OrtresdInternal.OrtresdInternal["Service"];
type Input<Name extends string> = Parameters<
  Client[`internal.background.${Name}` & keyof Client]
>[0];
interface Handlers {
  readonly "internal.background.configure"?: (input: Input<"configure">) => Effect.Effect<null>;
  readonly "internal.background.report"?: (input: Input<"report">) => Effect.Effect<null>;
  readonly "internal.background.removeClient"?: (
    input: Input<"removeClient">,
  ) => Effect.Effect<null>;
  readonly "internal.background.shouldRun"?: (input: Input<"shouldRun">) => Effect.Effect<boolean>;
}

const makePolicy = Effect.fn("makePolicy")(function* (handlers: Handlers) {
  const client = yield* RpcTest.makeClient(OrtresdInternal.OrtresdInternalRpcs, {
    disableFatalDefects: true,
  }).pipe(
    Effect.provide(
      OrtresdInternal.OrtresdInternalRpcs.toLayer({
        ...OrtresdInternalTestkit.tableDeferrals,
        ...OrtresdInternalTestkit.vcsDeferrals,
        ...handlers,
      }),
    ),
  );
  const monitor = yield* HostPowerMonitor.make(hostPower());
  const settings = yield* Ref.make<Settings>(DEFAULT_SERVER_SETTINGS);
  const settingsChanges = yield* PubSub.unbounded<Settings>();
  const context = yield* Layer.build(
    OrtresdBackgroundPolicy.layerProxy.pipe(
      Layer.provideMerge(
        Layer.mergeAll(
          Layer.succeed(OrtresdInternal.OrtresdInternal, client),
          Layer.succeed(HostPowerMonitor.HostPowerMonitor, monitor),
          Layer.mock(ServerSettings.ServerSettingsService)({
            getSettings: Ref.get(settings),
            streamChanges: Stream.fromPubSub(settingsChanges),
          }),
        ),
      ),
    ),
  );
  return {
    monitor,
    policy: yield* BackgroundPolicy.BackgroundPolicy.pipe(Effect.provide(context)),
    changeSettings: (next: Settings) =>
      Ref.set(settings, next).pipe(Effect.andThen(PubSub.publish(settingsChanges, next))),
  };
});

it.effect("lets ortresd's policy answer, and tells it of the clients served here", () =>
  Effect.gen(function* () {
    const calls: Array<readonly [string, unknown]> = [];
    const answer = yield* Ref.make(true);
    const { policy } = yield* makePolicy({
      "internal.background.configure": () => Effect.succeed(null),
      "internal.background.report": (input) =>
        Effect.sync(() => {
          calls.push(["report", input]);
          return null;
        }),
      "internal.background.removeClient": (input) =>
        Effect.sync(() => {
          calls.push(["remove", input]);
          return null;
        }),
      "internal.background.shouldRun": (input) =>
        Effect.sync(() => {
          calls.push(["ask", input]);
        }).pipe(Effect.andThen(Ref.get(answer))),
    });
    // No client is served here, so the policy here alone would say no.
    assert.isTrue(yield* policy.shouldRunOpportunisticWork);
    assert.isTrue(yield* policy.shouldRunScopeWork(scope));
    yield* policy.reportClientActivity(session, rpcClient, { ...report, clientId: "half \ud83d" });
    yield* Ref.set(answer, false);
    assert.isFalse(yield* policy.shouldRunOpportunisticWork);
    yield* policy.removeRpcClient(session, rpcClient);
    const client = { sessionId: session, rpcClientId: rpcClient };
    assert.deepStrictEqual(calls, [
      ["ask", {}],
      ["ask", { scope }],
      ["report", { ...client, input: { ...report, clientId: "half \ufffd" } }],
      ["ask", {}],
      ["remove", client],
    ]);
  }).pipe(Effect.scoped),
);

it.effect("sends the power state and the settings again when they change", () =>
  Effect.gen(function* () {
    const sent = yield* Queue.unbounded<{ suspended: boolean; profile: string }>();
    const attempts = yield* Ref.make(0);
    const { monitor, changeSettings } = yield* makePolicy({
      "internal.background.configure": (input) =>
        Effect.gen(function* () {
          if ((yield* Ref.updateAndGet(attempts, (count) => count + 1)) === 1) {
            return yield* Effect.die("not yet");
          }
          yield* Queue.offer(sent, {
            suspended: input.hostPower.suspended,
            profile: input.settings.profile,
          });
          return null;
        }),
    });
    const first = yield* Effect.forkChild(Queue.take(sent));
    yield* TestClock.adjust("5 seconds");
    assert.deepStrictEqual(yield* Fiber.join(first), { suspended: false, profile: "balanced" });
    yield* monitor.report(hostPower({ suspended: true }));
    assert.deepStrictEqual(yield* Queue.take(sent), { suspended: true, profile: "balanced" });
    yield* changeSettings({
      ...DEFAULT_SERVER_SETTINGS,
      backgroundActivity: { schemaVersion: 1, profile: "performance", overrides: {} },
    });
    assert.deepStrictEqual(yield* Queue.take(sent), { suspended: true, profile: "performance" });
  }).pipe(Effect.scoped),
);

it.effect("answers here for the clients served here when ortresd does not", () =>
  Effect.gen(function* () {
    // An ortresd from before it held the policy.
    const { policy } = yield* makePolicy({});
    assert.isFalse(yield* policy.shouldRunOpportunisticWork);
    yield* policy.reportClientActivity(session, rpcClient, report);
    assert.isTrue(yield* policy.shouldRunOpportunisticWork);
    assert.isTrue(yield* policy.shouldRunScopeWork(scope));
    assert.strictEqual((yield* policy.snapshot).leases.length, 1);
    yield* policy.removeRpcClient(session, rpcClient);
    assert.isFalse(yield* policy.shouldRunOpportunisticWork);
  }).pipe(Effect.scoped),
);

it.effect("does not wait for an ortresd that hangs, even in a finalizer", () =>
  Effect.gen(function* () {
    const { policy } = yield* makePolicy({
      "internal.background.report": () => Effect.never,
      "internal.background.removeClient": () => Effect.never,
      "internal.background.shouldRun": () => Effect.never,
    });
    const reported = yield* Effect.forkChild(
      policy.reportClientActivity(session, rpcClient, report),
    );
    yield* TestClock.adjust("2 seconds");
    yield* Fiber.join(reported);
    const asked = yield* Effect.forkChild(policy.shouldRunOpportunisticWork);
    yield* TestClock.adjust("2 seconds");
    assert.isTrue(yield* Fiber.join(asked));
    const removed = yield* Effect.forkChild(
      Effect.uninterruptible(policy.removeRpcClient(session, rpcClient)),
    );
    yield* TestClock.adjust("2 seconds");
    yield* Fiber.join(removed);
  }).pipe(Effect.scoped),
);
