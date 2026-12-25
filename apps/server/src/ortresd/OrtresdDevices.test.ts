import { assert, it } from "@effect/vitest";
import {
  DEFAULT_SERVER_SETTINGS,
  DeviceNotFoundError,
  type DeviceServiceState,
  LOCAL_DEVICE_HOST_ID,
  SecretProviderId,
  SecretProviderKind,
  type ServerSettings,
  ServerSettingsError,
  ThreadId,
} from "@ortres/contracts";
import * as SecretResolver from "@ortres/secret-provider-core/server/SecretResolver";
import * as HostProcess from "@ortres/shared/HostProcess";
import * as NetService from "@ortres/shared/Net";
import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Layer from "effect/Layer";
import * as Logger from "effect/Logger";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as PubSub from "effect/PubSub";
import * as Queue from "effect/Queue";
import * as Scope from "effect/Scope";
import * as Stream from "effect/Stream";
import { TestClock } from "effect/testing";
import * as FetchHttpClient from "effect/http/FetchHttpClient";
import { type Rpc, type RpcGroup, RpcTest } from "effect/rpc";

import * as ServerConfig from "../config.ts";
import * as DeviceService from "../device/DeviceService.ts";
import * as ProcessRunner from "../processRunner.ts";
import * as ServerOwnership from "../serverOwnership.ts";
import * as Settings from "../serverSettings.ts";
import * as OrtresdDevices from "./OrtresdDevices.ts";
import type { OrtresdDevicesRpcs } from "./OrtresdDevicesRpcs.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";
import * as OrtresdInternalTestkit from "./OrtresdInternalTestkit.ts";

const thread = ThreadId.make("thread-1");
const vault = SecretProviderId.make("vault");
const expoHost = {
  kind: "eas",
  id: "expo",
  label: "Expo",
  accessToken: "expo-secret",
  maxSessionMinutes: 30,
  idleMinutes: 10,
  maxConcurrentSessions: 2,
} as const;
const saved: ServerSettings = {
  ...DEFAULT_SERVER_SETTINGS,
  enableDeviceSupport: true,
  easDeviceHosts: [expoHost],
  secretProviders: {
    [vault]: {
      kind: SecretProviderKind.make("onepassword"),
      label: "Team vault",
      config: { account: "not-for-ortresd" },
    },
  },
};
const session = {
  threadId: thread,
  hostId: "expo",
  deviceId: "phone",
  platform: "ios",
  openedAt: "2026-01-01T00:00:00.000Z",
} as const;
const stateAt = (revision: number): DeviceServiceState => ({
  hosts: [],
  hostStatus: "ready",
  hostStatuses: {},
  devices: [],
  sessions: [session, { ...session, threadId: ThreadId.make("thread-2") }],
  onboardingCompleted: true,
  agentAccessEnabled: false,
  hubBasePath: "/api/device-hub",
  revision,
});

/** Settings a test changes, and a resolver with one secret. */
const makeServices = Effect.gen(function* () {
  const changes = yield* PubSub.unbounded<ServerSettings>();
  let settings = saved;
  let failures = 0;
  const layer = Layer.merge(
    Layer.mock(Settings.ServerSettingsService)({
      getSettings: Effect.suspend(() => {
        if (failures === 0) return Effect.succeed(settings);
        failures -= 1;
        return Effect.fail(
          new ServerSettingsError({ settingsPath: "settings.json", operation: "read-file" }),
        );
      }),
      updateSettings: (patch) =>
        Effect.suspend(() => {
          settings = { ...settings, ...patch } as ServerSettings;
          return PubSub.publish(changes, settings).pipe(Effect.as(settings));
        }),
      subscribeChanges: Effect.map(PubSub.subscribe(changes), Stream.fromSubscription),
    }),
    Layer.mock(SecretResolver.SecretResolver)({
      read: (references) =>
        Effect.succeed(
          references.map(({ reference }) => (reference === "lost" ? undefined : `${reference}!`)),
        ),
    }),
  );
  return {
    layer,
    failReads: (count: number) => {
      failures = count;
    },
  };
});

type Handlers = {
  readonly [
    Current in RpcGroup.Rpcs<typeof OrtresdDevicesRpcs> as Current["_tag"]
  ]?: Rpc.ToHandlerFn<Current, never>;
};

const makeOrtresd = (handlers: Handlers) =>
  RpcTest.makeClient(OrtresdInternal.OrtresdInternalRpcs, { disableFatalDefects: true }).pipe(
    Effect.provide(
      OrtresdInternal.OrtresdInternalRpcs.toLayer({
        ...OrtresdInternalTestkit.tableDeferrals,
        ...OrtresdInternalTestkit.vcsDeferrals,
        "internal.devices.settings": () => Effect.succeed(null),
        ...handlers,
      }),
    ),
  );

/** What the real service needs besides, and the ones here do not use. */
const layerUnused = Layer.mergeAll(
  FetchHttpClient.layer,
  Layer.mock(ProcessRunner.ProcessRunner)({}),
  NetService.layer,
  NodeCrypto.layer,
).pipe(Layer.provide(NodeServices.layer));

const layerSurroundings = Layer.mergeAll(
  ServerConfig.layerTest(process.cwd(), { prefix: "ortres-devices-" }),
  Layer.succeed(HostProcess.ExecutablePath, "/opt/node"),
  Layer.succeed(HostProcess.IsExecutable, false),
  Layer.succeed(HostProcess.Environment, { PATH: "/opt/bin", OTHER: "not-for-ortresd" }),
).pipe(Layer.provideMerge(NodeServices.layer));

/** The proxy over a fake ortresd that answers `handlers`. */
const makeDevices = (handlers: Handlers) =>
  Effect.gen(function* () {
    const services = yield* makeServices;
    const client = yield* makeOrtresd(handlers);
    const context = yield* Layer.build(
      OrtresdDevices.layerProxy.pipe(
        Layer.provideMerge(OrtresdDevices.layer),
        Layer.provide(services.layer),
        Layer.provide(Layer.succeed(OrtresdInternal.OrtresdInternal, client)),
        Layer.provide(layerSurroundings),
      ),
    );
    return {
      ...services,
      devices: yield* DeviceService.DeviceService.pipe(Effect.provide(context)),
      handlers: yield* OrtresdDevices.makeHandlers.pipe(Effect.provide(context)),
    };
  });

it.effect("dies until the settings are there", () =>
  Effect.gen(function* () {
    const handlers = yield* OrtresdDevices.makeHandlers;
    assert.isTrue(Exit.isFailure(yield* Effect.exit(handlers.deviceSecrets([]))));
    assert.isTrue(Exit.isFailure(yield* Effect.exit(handlers.deviceSettingsUpdate({}))));
  }).pipe(Effect.provide(OrtresdDevices.layer)),
);

it.effect("sends the device settings now and after each change, and nothing else of them", () =>
  Effect.gen(function* () {
    const sent = yield* Queue.unbounded<{
      readonly revision: number;
      readonly settings: unknown;
    }>();
    const { handlers } = yield* makeDevices({
      "internal.devices.settings": (input) => Queue.offer(sent, input).pipe(Effect.as(null)),
    });
    const settings = {
      enableDeviceSupport: true,
      enableAgentDeviceAccess: false,
      deviceOnboardingCompleted: false,
      deviceHosts: [],
      easDeviceHosts: [expoHost],
      simlockDeviceHosts: [],
      simlockDeviceHostsEnabled: false,
      secretProviders: { vault: { label: "Team vault" } },
    };
    const { baseDir: _, ...first } = (yield* Queue.take(sent)) as Record<string, unknown>;
    assert.deepStrictEqual(first, {
      revision: 1,
      settings,
      process: { executablePath: "/opt/node", isExecutable: false },
      environment: { PATH: "/opt/bin" },
    });

    const changed = { ...settings, enableAgentDeviceAccess: true };
    const answer = yield* handlers.deviceSettingsUpdate({ enableAgentDeviceAccess: true });
    assert.deepStrictEqual(answer.settings, changed);
    const second = yield* Queue.take(sent);
    assert.deepStrictEqual(second.settings, changed);
    assert.deepStrictEqual([answer.revision, second.revision].toSorted(), [2, 3]);
  }).pipe(Effect.scoped),
);

it.effect("sends the settings again until ortresd has them", () =>
  Effect.gen(function* () {
    const sent = yield* Queue.unbounded<number>();
    let refusals = 2;
    yield* makeDevices({
      "internal.devices.settings": ({ revision }) =>
        Queue.offer(sent, revision).pipe(
          Effect.andThen(
            Effect.suspend(() => {
              refusals -= 1;
              return refusals < 0 ? Effect.succeed(null) : Effect.die("The hosts are not there");
            }),
          ),
        ),
    });
    assert.strictEqual(yield* Queue.take(sent), 1);
    yield* TestClock.adjust("1 second");
    assert.strictEqual(yield* Queue.take(sent), 2);
    yield* TestClock.adjust("2 seconds");
    assert.strictEqual(yield* Queue.take(sent), 3);
    yield* TestClock.adjust("1 minute");
    assert.isTrue(Option.isNone(yield* Queue.poll(sent)));
  }).pipe(Effect.scoped),
);

it.effect("reads secrets with the resolver of this server", () =>
  Effect.gen(function* () {
    const { handlers } = yield* makeDevices({});
    const values = yield* handlers.deviceSecrets([
      { provider: "vault", reference: "token" },
      { provider: "vault", reference: "lost" },
    ]);
    assert.deepStrictEqual(values, ["token!", null]);
  }).pipe(Effect.scoped),
);

it.effect("passes requests on to ortresd with its answers and errors", () =>
  Effect.gen(function* () {
    const asked: Array<unknown> = [];
    const missing = new DeviceNotFoundError({ hostId: "expo", deviceId: "gone" });
    const { devices } = yield* makeDevices({
      "internal.devices.open": (input) =>
        Effect.sync(() => {
          asked.push(input);
          return session;
        }),
      "internal.devices.detail": () => Effect.fail(missing),
      "internal.devices.state": () => Effect.succeed(stateAt(1)),
      "internal.devices.agentLauncher": () => Effect.succeed(null),
      "internal.devices.screenshot": ({ deviceId }) =>
        Effect.succeed({
          device: {
            hostId: "expo",
            id: deviceId,
            name: "iPhone",
            platform: "ios" as const,
            version: "26.0",
            booted: true,
            physical: false,
          },
          png: new Uint8Array([137, 80, 78, 71, 255]),
        }),
    });
    const input = { threadId: thread, deviceId: "phone", platform: "ios" } as const;
    assert.deepStrictEqual(
      yield* devices.open({ ...input, hostId: undefined }, { workspaceRoot: "/repo" }),
      session,
    );
    yield* devices.open(input, { workspaceRoot: undefined });
    assert.deepStrictEqual(asked, [{ input, context: { workspaceRoot: "/repo" } }, { input }]);
    assert.deepStrictEqual(yield* Effect.flip(devices.detail({ deviceId: "gone" })), missing);
    assert.deepStrictEqual(yield* devices.sessionsForThread(thread), [session]);
    const launcher = yield* devices.agentLauncher({
      threadId: thread,
      hostId: "expo",
      deviceId: "phone",
      targetArgs: [],
    });
    assert.isTrue(Option.isNone(launcher));
    const { png } = yield* devices.screenshot({ deviceId: "phone" });
    assert.deepStrictEqual([...png], [137, 80, 78, 71, 255]);
  }).pipe(Effect.scoped),
);

it.effect("says which hosts have a device as the service here would", () =>
  Effect.gen(function* () {
    const hosts = [{ id: "a", label: "Mac" }, { id: "b" }];
    const { devices } = yield* makeDevices({
      "internal.devices.locateDevice": ({ deviceId }) =>
        deviceId === "none"
          ? Effect.succeed(null)
          : Effect.fail({ _tag: "DeviceHostAmbiguousError" as const, deviceId, hosts }),
      "internal.devices.locateSession": ({ deviceId }) =>
        Effect.fail({
          _tag: "DeviceOnOtherHostError" as const,
          deviceId,
          host: { id: "c" },
          hosts,
        }),
    });
    assert.isTrue(Option.isNone(yield* devices.locateDevice({ deviceId: "none" })));
    const ambiguous = yield* Effect.flip(devices.locateDevice({ deviceId: "d" }));
    assert.instanceOf(ambiguous, DeviceService.DeviceHostAmbiguousError);
    assert.strictEqual(ambiguous.message, "Device d is on more than one host: Mac, host b.");
    const elsewhere = yield* Effect.flip(
      devices.locateSession({ threadId: thread, hostId: "c", deviceId: "d" }),
    );
    assert.instanceOf(elsewhere, DeviceService.DeviceOnOtherHostError);
    assert.strictEqual(elsewhere.message, "Device d is not on host c. It is on Mac, host b.");
  }).pipe(Effect.scoped),
);

it.effect("asks ortresd where a host with several upstreams sends a request", () =>
  Effect.gen(function* () {
    const asked: Array<unknown> = [];
    const upstream = { url: "https://preview.test/x", headers: { cookie: "c" }, protocols: ["p"] };
    const { devices } = yield* makeDevices({
      "internal.devices.currentReadiness": ({ hostId }) =>
        Effect.succeed({
          hostId: hostId ?? LOCAL_DEVICE_HOST_ID,
          hub: { origin: "http://hub.test", token: "hub-token" },
          routes: hostId === "expo",
        }),
      "internal.devices.upstream": (input) =>
        Effect.sync(() => {
          asked.push(input);
          return upstream;
        }),
    });
    const local = yield* devices.currentReadiness();
    assert.deepStrictEqual(local, {
      hostId: LOCAL_DEVICE_HOST_ID,
      hub: { origin: "http://hub.test", token: "hub-token" },
    });
    const expo = yield* devices.currentReadiness("expo");
    const search = new URLSearchParams("device=a&device=b");
    assert.deepStrictEqual(yield* expo!.upstream!("/x", search), upstream);
    const pairs = [
      ["device", "a"],
      ["device", "b"],
    ];
    assert.deepStrictEqual(asked, [{ hostId: "expo", path: "/x", search: pairs }]);
  }).pipe(Effect.scoped),
);

it.effect("opens nothing here when ortresd does not answer, and hides no session", () =>
  Effect.gen(function* () {
    const { devices } = yield* makeDevices({});
    const input = { threadId: thread, deviceId: "phone", platform: "ios" } as const;
    const local = yield* Effect.flip(devices.open(input));
    assert.strictEqual(
      local.message,
      "This machine is unavailable: Device support did not answer. Try again.",
    );
    const expo = yield* Effect.flip(devices.open({ ...input, hostId: "expo" }));
    assert.strictEqual(
      expo.message,
      "Device host expo is unavailable: Device support did not answer. Try again.",
    );
    assert.isTrue(Exit.isFailure(yield* Effect.exit(devices.sessionsForThread(thread))));
    assert.isNull(yield* devices.currentReadiness());
  }).pipe(Effect.scoped),
);

it.effect("follows the state, and again after the stream broke", () =>
  Effect.gen(function* () {
    let streams = 0;
    const { devices } = yield* makeDevices({
      "internal.devices.stream": () =>
        Stream.suspend(() => {
          streams += 1;
          return streams === 1
            ? Stream.make(stateAt(1), stateAt(2))
            : Stream.concat(Stream.make(stateAt(5)), Stream.never);
        }),
    });
    const subscription = yield* devices.subscribe;
    assert.strictEqual((yield* PubSub.take(subscription)).revision, 2);
    yield* TestClock.adjust("1 second");
    assert.strictEqual((yield* PubSub.take(subscription)).revision, 5);
  }).pipe(Effect.scoped),
);

it.effect(
  "starts without devices while an ortresd still ends its own, and has them on a later use",
  () =>
    Effect.gen(function* () {
      const { stateDir } = yield* ServerConfig.ServerConfig;
      const runtimeState = (yield* Path.Path).join(stateDir, "device", "server-runtime.json");
      const ending = yield* Scope.make();
      yield* ServerOwnership.holdServerOwnershipLock(runtimeState).pipe(Scope.provide(ending));
      const services = yield* makeServices;
      let starts = 0;
      const layerLive = Layer.effect(
        DeviceService.DeviceService,
        Effect.gen(function* () {
          starts += 1;
          const changes = yield* PubSub.unbounded<DeviceServiceState>();
          return {
            ...(yield* DeviceService.DeviceService),
            state: Effect.succeed(stateAt(7)),
            subscribe: PubSub.subscribe(changes),
            open: () => Effect.succeed(session),
          };
        }),
      ).pipe(Layer.provide(Layer.mock(DeviceService.DeviceService)({})));
      // The clock stands still, so this does not wait for the other process.
      const context = yield* Layer.build(
        OrtresdDevices.layerOwning(layerLive).pipe(
          Layer.provide(Layer.merge(services.layer, layerUnused)),
        ),
      );
      const devices = Context.get(context, DeviceService.DeviceService);
      const reason = "Another Ortres server is still ending its devices. Try again shortly.";
      const state = yield* devices.state;
      assert.strictEqual(state.hostStatus, "failed");
      assert.strictEqual(state.hostStatusDetail, reason);
      assert.deepStrictEqual(state.hostStatuses, { local: { status: "failed", detail: reason } });
      const input = { threadId: thread, deviceId: "phone", platform: "ios" } as const;
      const refused = yield* Effect.flip(devices.open(input));
      assert.strictEqual(refused.message, `This machine is unavailable: ${reason}`);
      assert.deepStrictEqual(yield* devices.sessionsForThread(thread), []);
      assert.isNull(yield* devices.currentReadiness());
      assert.strictEqual(starts, 0);

      const subscription = yield* devices.subscribe;
      yield* Scope.close(ending, Exit.void);
      assert.deepStrictEqual(yield* devices.open(input), session);
      assert.strictEqual((yield* PubSub.take(subscription)).revision, 7);
      yield* TestClock.adjust("1 minute");
      assert.strictEqual(starts, 1);
      assert.isTrue(ServerOwnership.isServerOwnershipHeld(runtimeState));
    }).pipe(Effect.scoped, Effect.provide(layerSurroundings)),
);

it.effect("owns the devices from the start when nothing else has them", () =>
  Effect.gen(function* () {
    const { stateDir } = yield* ServerConfig.ServerConfig;
    const runtimeState = (yield* Path.Path).join(stateDir, "device", "server-runtime.json");
    const services = yield* makeServices;
    const layerLive = Layer.mock(DeviceService.DeviceService)({
      state: Effect.succeed(stateAt(7)),
    });
    yield* Effect.gen(function* () {
      const { state } = yield* DeviceService.DeviceService;
      assert.strictEqual((yield* state).revision, 7);
      assert.isTrue(ServerOwnership.isServerOwnershipHeld(runtimeState));
    }).pipe(
      Effect.provide(
        OrtresdDevices.layerOwning(layerLive).pipe(
          Layer.provide(Layer.merge(services.layer, layerUnused)),
        ),
      ),
    );
    assert.isFalse(ServerOwnership.isServerOwnershipHeld(runtimeState));
  }).pipe(Effect.scoped, Effect.provide(layerSurroundings)),
);

it.effect("logs no secret when ortresd refuses the settings", () => {
  const logged: Array<string> = [];
  const logger = Logger.make((options) => {
    logged.push(Logger.formatJson.log(options));
  });
  return Effect.gen(function* () {
    const sent = yield* Queue.unbounded<string>();
    yield* makeDevices({
      "internal.devices.settings": (input) =>
        Queue.offer(sent, JSON.stringify(input)).pipe(
          Effect.andThen(Effect.die(`Refused ${JSON.stringify(input)}`)),
        ),
    });
    assert.include(yield* Queue.take(sent), "expo-secret");
    yield* TestClock.adjust("1 second");
    yield* Queue.take(sent);
    const text = logged.join("\n");
    assert.include(text, "Could not send the device settings to ortresd");
    assert.notInclude(text, "expo-secret");
  }).pipe(Effect.scoped, Effect.provide(Logger.layer([logger])));
});
