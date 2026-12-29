import {
  DEFAULT_SERVER_SETTINGS,
  DeviceEasAccountError,
  DeviceError,
  type DeviceHostId,
  DeviceHostUnavailableError,
  type DeviceServiceState,
  DeviceSimlockIdentityError,
  LOCAL_DEVICE_HOST_ID,
  LOCAL_DEVICE_HOST_LABEL,
  SecretReference,
  type ServerSettings,
  type ServerSettingsError,
  ServerSettingsPatch,
} from "@ortres/contracts";
import * as SecretResolver from "@ortres/secret-provider-core/server/SecretResolver";
import * as HostProcess from "@ortres/shared/HostProcess";
import * as Cause from "effect/Cause";
import * as Context from "effect/Context";
import * as Deferred from "effect/Deferred";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as PubSub from "effect/PubSub";
import * as Schedule from "effect/Schedule";
import * as Schema from "effect/Schema";
import * as Semaphore from "effect/Semaphore";
import * as Stream from "effect/Stream";

import * as ServerConfig from "../config.ts";
import * as DeviceService from "../device/DeviceService.ts";
import { readRepairedEnvironment } from "../os-jank.ts";
import * as SecretResolverLayer from "../secrets/SecretResolver.ts";
import * as Settings from "../serverSettings.ts";
import type { HubAccess, LocateError } from "./OrtresdDevicesRpcs.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";
import * as OrtresdTables from "./OrtresdTables.ts";

interface Services {
  readonly settings: Settings.ServerSettingsService["Service"];
  readonly secrets: SecretResolver.SecretResolver["Service"];
}

interface Snapshot {
  /** Rises with each read, so ortresd can tell which of two is the later. */
  readonly revision: number;
  readonly settings: unknown;
}

/** What the device service reads of the settings, whose secrets ortresd needs to reach hosts. */
const deviceSettings = (settings: ServerSettings) => ({
  enableDeviceSupport: settings.enableDeviceSupport,
  enableAgentDeviceAccess: settings.enableAgentDeviceAccess,
  deviceOnboardingCompleted: settings.deviceOnboardingCompleted,
  deviceHosts: settings.deviceHosts,
  easDeviceHosts: settings.easDeviceHosts,
  simlockDeviceHosts: settings.simlockDeviceHosts,
  simlockDeviceHostsEnabled: settings.simlockDeviceHostsEnabled,
  secretProviders: Object.fromEntries(
    Object.entries(settings.secretProviders).map(([id, { label }]) => [id, { label }]),
  ),
});

/**
 * The settings and secrets of the device service in ortresd. `layerProxy` fills it before anything
 * can use a device; ortresd's requests are served above it.
 */
export class OrtresdDevices extends Context.Service<
  OrtresdDevices,
  {
    readonly register: (services: Services) => Effect.Effect<void>;
    /** Dies while nothing is registered. */
    readonly services: Effect.Effect<Services>;
    readonly snapshot: Effect.Effect<Snapshot, ServerSettingsError>;
  }
>()("ortres/ortresd/OrtresdDevices") {}

export const layer = Layer.effect(
  OrtresdDevices,
  Effect.gen(function* () {
    const reading = yield* Semaphore.make(1);
    let registered: Services | null = null;
    let revision = 0;
    const services = Effect.suspend(() =>
      registered === null
        ? Effect.die("The device settings are not registered yet")
        : Effect.succeed(registered),
    );
    return {
      register: Effect.fn("OrtresdDevices.register")(function* (services: Services) {
        yield* Effect.sync(() => {
          registered = services;
        });
      }),
      services,
      // One at a time: a later revision never carries earlier settings.
      snapshot: services.pipe(
        Effect.flatMap(({ settings }) => settings.getSettings),
        Effect.map((settings) => {
          revision += 1;
          return { revision, settings: OrtresdTables.wireInput(deviceSettings(settings)) };
        }),
        reading.withPermits(1),
      ),
    };
  }),
);

const decodePatch = Schema.decodeUnknownEffect(ServerSettingsPatch);
const decodeReferences = Schema.decodeUnknownEffect(Schema.Array(SecretReference));

/** For ortresd's device service: the settings it changes, and the secrets this server caches. */
export const makeHandlers = Effect.gen(function* () {
  const devices = yield* OrtresdDevices;
  return {
    deviceSettingsUpdate: Effect.fn("OrtresdDevices.deviceSettingsUpdate")(function* (
      payload: unknown,
    ) {
      const { settings } = yield* devices.services;
      const patch = yield* decodePatch(payload).pipe(Effect.orDie);
      yield* settings.updateSettings(patch).pipe(Effect.orDie);
      return yield* devices.snapshot.pipe(Effect.orDie);
    }),
    deviceSecrets: Effect.fn("OrtresdDevices.deviceSecrets")(function* (payload: unknown) {
      const { secrets } = yield* devices.services;
      const references = yield* decodeReferences(payload).pipe(Effect.orDie);
      const values = yield* secrets.read(references);
      return values.map((value) => value ?? null);
    }),
  };
});

/** Past ortresd's own 30 s wait for the service to start. */
const READ_TIMEOUT = Duration.seconds(35);
/** Past an install and the boot of a cloud device. The service ends its own steps before. */
const WORK_TIMEOUT = Duration.minutes(30);
const RETRY = Schedule.min([Schedule.exponential("1 second"), Schedule.spaced("30 seconds")]);
const UNANSWERED = "Device support did not answer. Try again.";

const isDeviceError = Schema.is(DeviceError);
const isEasAccountError = Schema.is(DeviceEasAccountError);
const isSimlockIdentityError = Schema.is(DeviceSimlockIdentityError);

/** `there`, whose own errors `isExpected` knows. `orElse` runs when ortresd did not answer. */
const answered = <A, E, Known extends E, B, F>(
  there: Effect.Effect<A, E>,
  options: {
    readonly timeout: Duration.Duration;
    readonly isExpected: (error: unknown) => error is Known;
    readonly orElse: () => Effect.Effect<B, F>;
  },
): Effect.Effect<A | B, Known | F> =>
  there.pipe(
    Effect.timeout(options.timeout),
    Effect.catchCause((cause): Effect.Effect<B, Known | F> => {
      if (Cause.hasInterruptsOnly(cause)) return Effect.interrupt;
      const error = Cause.findErrorOption(cause);
      if (Option.isSome(error) && options.isExpected(error.value)) return Effect.fail(error.value);
      return Effect.logWarning("ortresd did not answer for the devices", { cause }).pipe(
        Effect.andThen(options.orElse()),
      );
    }),
  );

const unavailable = (hostId: DeviceHostId = LOCAL_DEVICE_HOST_ID) =>
  new DeviceHostUnavailableError({
    hostId,
    ...(hostId === LOCAL_DEVICE_HOST_ID ? { hostLabel: LOCAL_DEVICE_HOST_LABEL } : {}),
    reason: UNANSWERED,
  });

const works = <A, E>(there: Effect.Effect<A, E | DeviceError>, hostId?: DeviceHostId) =>
  answered(there, {
    timeout: WORK_TIMEOUT,
    isExpected: isDeviceError,
    orElse: () => Effect.fail(unavailable(hostId)),
  });

const isNoError = (_error: unknown): _error is never => false;

/** A read that cannot fail. It dies unanswered: "no sessions" would let a cleanup skip them. */
const reads = <A, E>(there: Effect.Effect<A, E>, timeout = READ_TIMEOUT) =>
  answered(there, { timeout, isExpected: isNoError, orElse: () => Effect.die(UNANSWERED) });

const isLocateError = (error: unknown): error is LocateError =>
  typeof error === "object" &&
  error !== null &&
  "_tag" in error &&
  (error._tag === "DeviceHostAmbiguousError" || error._tag === "DeviceOnOtherHostError");

const locates = <A, E>(there: Effect.Effect<A | null, E | LocateError>) =>
  answered(there, {
    timeout: READ_TIMEOUT,
    isExpected: isLocateError,
    orElse: () => Effect.die(UNANSWERED),
  }).pipe(
    Effect.map(Option.fromNullOr),
    Effect.mapError((error) =>
      error._tag === "DeviceHostAmbiguousError"
        ? new DeviceService.DeviceHostAmbiguousError(error)
        : new DeviceService.DeviceOnOtherHostError(error),
    ),
  );

const onHost = (hostId: DeviceHostId | undefined) => (hostId === undefined ? {} : { hostId });

const makeProxy = Effect.gen(function* () {
  const ortresd = yield* OrtresdInternal.OrtresdDeviceCalls;

  const hubAccess = ({ hostId, hub, routes }: HubAccess): DeviceService.DeviceHubAccess => ({
    hostId,
    hub,
    ...(routes
      ? {
          upstream: (path: string, search: URLSearchParams) =>
            reads(ortresd["internal.devices.upstream"]({ hostId, path, search: [...search] })),
        }
      : {}),
  });
  const maybeHubAccess = (access: HubAccess | null) => (access === null ? null : hubAccess(access));

  const state = reads(ortresd["internal.devices.state"]());

  /** Follows ortresd's stream for as long as the scope lives. */
  const subscribe = Effect.gen(function* () {
    const changes = yield* Effect.acquireRelease(
      PubSub.unbounded<DeviceServiceState>(),
      PubSub.shutdown,
    );
    const subscription = yield* PubSub.subscribe(changes);
    const following = yield* Deferred.make<void>();
    yield* Effect.suspend(() =>
      ortresd["internal.devices.stream"]().pipe(
        // The first is the state now, which a subscriber reads itself. After the stream broke it
        // stands for the changes in between.
        Stream.runForEach((next) =>
          Deferred.succeed(following, undefined).pipe(
            Effect.flatMap((isFirst) => (isFirst ? Effect.void : PubSub.publish(changes, next))),
          ),
        ),
      ),
    ).pipe(
      Effect.catchCause((cause) =>
        Cause.hasInterruptsOnly(cause)
          ? Effect.interrupt
          : Effect.logWarning("The device state stream from ortresd failed", { cause }),
      ),
      Effect.andThen(Effect.sleep("1 second")),
      Effect.forever,
      Effect.forkScoped,
    );
    yield* reads(Deferred.await(following));
    return subscription;
  });

  return DeviceService.DeviceService.of({
    testHost: Effect.fn("OrtresdDevices.testHost")((config) =>
      works(ortresd["internal.devices.testHost"](config), config.id),
    ),
    easAccount: Effect.fn("OrtresdDevices.easAccount")((input) =>
      answered(ortresd["internal.devices.easAccount"](OrtresdTables.wireInput(input)), {
        timeout: WORK_TIMEOUT,
        isExpected: isEasAccountError,
        orElse: () => Effect.fail(new DeviceEasAccountError({ reason: UNANSWERED })),
      }),
    ),
    simlockIdentity: Effect.fn("OrtresdDevices.simlockIdentity")((input) =>
      answered(ortresd["internal.devices.simlockIdentity"](OrtresdTables.wireInput(input)), {
        timeout: WORK_TIMEOUT,
        isExpected: isSimlockIdentityError,
        orElse: () => Effect.fail(new DeviceSimlockIdentityError({ reason: UNANSWERED })),
      }),
    ),
    agentTarget: Effect.fn("OrtresdDevices.agentTarget")(({ threadId, hostId, deviceId }) =>
      works(ortresd["internal.devices.agentTarget"]({ threadId, hostId, deviceId }), hostId),
    ),
    agentLauncher: Effect.fn("OrtresdDevices.agentLauncher")(
      ({ threadId, hostId, deviceId, targetArgs }) =>
        works(
          ortresd["internal.devices.agentLauncher"]({ threadId, hostId, deviceId, targetArgs }),
          hostId,
        ).pipe(Effect.map(Option.fromNullOr)),
    ),
    state,
    subscribe,
    configure: Effect.fn("OrtresdDevices.configure")((input) =>
      works(ortresd["internal.devices.configure"](OrtresdTables.wireInput(input))),
    ),
    list: works(ortresd["internal.devices.list"]()),
    updateTool: Effect.fn("OrtresdDevices.updateTool")((tool) =>
      works(ortresd["internal.devices.updateTool"]({ tool })),
    ),
    inspect: reads(ortresd["internal.devices.inspect"](), WORK_TIMEOUT),
    retryHost: Effect.fn("OrtresdDevices.retryHost")((hostId) =>
      works(ortresd["internal.devices.retryHost"]({ hostId }), hostId),
    ),
    open: Effect.fn("OrtresdDevices.open")((input, context) =>
      works(
        ortresd["internal.devices.open"]({
          input: OrtresdTables.wireInput(input),
          ...(context?.workspaceRoot === undefined
            ? {}
            : { context: { workspaceRoot: context.workspaceRoot } }),
        }),
        input.hostId,
      ),
    ),
    close: Effect.fn("OrtresdDevices.close")((input) =>
      works(ortresd["internal.devices.close"](OrtresdTables.wireInput(input)), input.hostId).pipe(
        Effect.asVoid,
      ),
    ),
    shutdown: Effect.fn("OrtresdDevices.shutdown")((input) =>
      works(
        ortresd["internal.devices.shutdown"](OrtresdTables.wireInput(input)),
        input.hostId,
      ).pipe(Effect.asVoid),
    ),
    detail: Effect.fn("OrtresdDevices.detail")((input) =>
      works(ortresd["internal.devices.detail"](OrtresdTables.wireInput(input)), input.hostId),
    ),
    action: Effect.fn("OrtresdDevices.action")((input) =>
      works(ortresd["internal.devices.action"](OrtresdTables.wireInput(input)), input.hostId),
    ),
    screenshot: Effect.fn("OrtresdDevices.screenshot")(({ hostId, deviceId }) =>
      works(ortresd["internal.devices.screenshot"]({ ...onHost(hostId), deviceId }), hostId),
    ),
    locateDevice: Effect.fn("OrtresdDevices.locateDevice")(({ hostId, deviceId }) =>
      locates(ortresd["internal.devices.locateDevice"]({ ...onHost(hostId), deviceId })),
    ),
    locateSession: Effect.fn("OrtresdDevices.locateSession")(({ threadId, hostId, deviceId }) =>
      locates(ortresd["internal.devices.locateSession"]({ threadId, ...onHost(hostId), deviceId })),
    ),
    readiness: Effect.fn("OrtresdDevices.readiness")((hostId) =>
      works(ortresd["internal.devices.readiness"](onHost(hostId)), hostId).pipe(
        Effect.map(hubAccess),
      ),
    ),
    readinessIfSupported: Effect.fn("OrtresdDevices.readinessIfSupported")((hostId) =>
      works(ortresd["internal.devices.readinessIfSupported"](onHost(hostId)), hostId).pipe(
        Effect.map(maybeHubAccess),
      ),
    ),
    agentReadinessIfSupported: Effect.fn("OrtresdDevices.agentReadinessIfSupported")((hostId) =>
      works(ortresd["internal.devices.agentReadinessIfSupported"](onHost(hostId)), hostId).pipe(
        Effect.map(maybeHubAccess),
      ),
    ),
    // The hub proxy answers "not running" to null, which clients try again.
    currentReadiness: Effect.fn("OrtresdDevices.currentReadiness")((hostId) =>
      answered(ortresd["internal.devices.currentReadiness"](onHost(hostId)), {
        timeout: READ_TIMEOUT,
        isExpected: isNoError,
        orElse: () => Effect.succeed(null),
      }).pipe(Effect.map(maybeHubAccess)),
    ),
    sessionsForThread: Effect.fn("OrtresdDevices.sessionsForThread")((threadId) =>
      Effect.map(state, ({ sessions }) =>
        sessions.filter((session) => session.threadId === threadId),
      ),
    ),
  });
});

/** Sends the settings now, which starts the service in ortresd, and after each change. */
const sendSettings = Effect.fn("OrtresdDevices.sendSettings")(function* (services: Services) {
  const ortresd = yield* OrtresdInternal.OrtresdDeviceCalls;
  const devices = yield* OrtresdDevices;
  const { baseDir } = yield* ServerConfig.ServerConfig;
  const environment = yield* HostProcess.Environment;
  const process = {
    executablePath: yield* HostProcess.ExecutablePath,
    isExecutable: yield* HostProcess.IsExecutable,
  };
  // Subscribed before the first read, so a change during it is not missed.
  const changes = yield* services.settings.subscribeChanges;
  const send = devices.snapshot.pipe(
    Effect.flatMap((snapshot) =>
      ortresd["internal.devices.settings"]({
        ...snapshot,
        baseDir,
        process,
        environment: readRepairedEnvironment(environment),
      }),
    ),
    Effect.catchCause((cause) =>
      Cause.hasInterruptsOnly(cause)
        ? Effect.interrupt
        : // The cause is not logged: it can hold the settings' secrets.
          Effect.logWarning("Could not send the device settings to ortresd").pipe(
            Effect.andThen(Effect.fail("unsent" as const)),
          ),
    ),
    Effect.retry(RETRY),
  );
  yield* Stream.concat(Stream.make(undefined), changes).pipe(
    Stream.runForEach(() => send),
    Effect.forkScoped,
  );
});

/**
 * `DeviceService` in ortresd, whose hosts' sessions cost money and hold devices. A request it does
 * not answer fails: a service here would open them a second time.
 */
export const layerProxy = Layer.effect(
  DeviceService.DeviceService,
  Effect.gen(function* () {
    const services = {
      settings: yield* Settings.ServerSettingsService,
      secrets: yield* SecretResolver.SecretResolver,
    };
    yield* (yield* OrtresdDevices).register(services);
    yield* sendSettings(services);
    return yield* makeProxy;
  }),
);

const layerInOrtresd = layerProxy.pipe(
  Layer.provide(OrtresdInternal.layerFromConfig),
  Layer.provide(SecretResolverLayer.layer),
);

const NO_ORTRESD = "Devices need Ortres's Rust server, which is not running here.";

const LOCAL_HOST = {
  id: LOCAL_DEVICE_HOST_ID,
  label: LOCAL_DEVICE_HOST_LABEL,
  kind: "local",
  platforms: [],
  hubInstalled: false,
  agentDeviceInstalled: false,
} as const;

/** Without ortresd nothing runs a device: the panel says why, and agents start without its tools. */
export const layerUnavailable = Layer.effect(
  DeviceService.DeviceService,
  Effect.gen(function* () {
    const settings = yield* Settings.ServerSettingsService;
    const changes = yield* PubSub.unbounded<DeviceServiceState>();

    const refused = Effect.fail(
      new DeviceHostUnavailableError({
        hostId: LOCAL_DEVICE_HOST_ID,
        hostLabel: LOCAL_DEVICE_HOST_LABEL,
        reason: NO_ORTRESD,
      }),
    );
    const refuse = () => refused;
    const answer =
      <A>(value: A) =>
      () =>
        Effect.succeed(value);
    const refuseWith =
      <E>(error: E) =>
      () =>
        Effect.fail(error);
    const state = settings.getSettings.pipe(
      Effect.orElseSucceed(() => DEFAULT_SERVER_SETTINGS),
      Effect.map((current): DeviceServiceState => ({
        hosts: [LOCAL_HOST],
        ...(current.enableDeviceSupport
          ? {
              hostStatus: "failed",
              hostStatusDetail: NO_ORTRESD,
              hostStatuses: { [LOCAL_DEVICE_HOST_ID]: { status: "failed", detail: NO_ORTRESD } },
            }
          : { hostStatus: "disabled", hostStatuses: {} }),
        devices: [],
        sessions: [],
        onboardingCompleted: current.deviceOnboardingCompleted,
        agentAccessEnabled: current.enableAgentDeviceAccess,
        hubBasePath: DeviceService.DEVICE_HUB_ROUTE_PREFIX,
        revision: 0,
      })),
    );

    return DeviceService.DeviceService.of({
      testHost: refuse,
      easAccount: refuseWith(new DeviceEasAccountError({ reason: NO_ORTRESD })),
      simlockIdentity: refuseWith(new DeviceSimlockIdentityError({ reason: NO_ORTRESD })),
      agentTarget: refuse,
      agentLauncher: refuse,
      state,
      subscribe: PubSub.subscribe(changes),
      configure: refuse,
      list: state,
      updateTool: refuse,
      inspect: state,
      retryHost: refuse,
      open: refuse,
      close: answer(undefined),
      shutdown: refuse,
      detail: refuse,
      action: refuse,
      screenshot: refuse,
      locateDevice: answer(Option.none()),
      locateSession: answer(Option.none()),
      readiness: refuse,
      readinessIfSupported: answer(null),
      agentReadinessIfSupported: answer(null),
      currentReadiness: answer(null),
      sessionsForThread: answer([]),
    });
  }),
);

export const layerDevice = Layer.unwrap(
  Effect.map(
    OrtresdInternal.OrtresdInternalConfig,
    Option.match({ onNone: () => layerUnavailable, onSome: () => layerInOrtresd }),
  ),
);
