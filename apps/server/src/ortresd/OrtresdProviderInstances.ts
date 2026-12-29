import {
  ProviderDriverKind,
  ProviderInstanceId,
  ServerProvider,
  type ProviderDriverKind as DriverKind,
} from "@ortres/contracts";
import type { ProviderInstance } from "@ortres/provider-core/server/driver";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Path from "effect/Path";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";

import * as ProviderAuthService from "../provider/ProviderAuthService.ts";
import * as ProviderInstanceRegistry from "../provider/ProviderInstanceRegistry.ts";
import { sdkWorkerLaunch } from "../provider/ProviderOrchestrationAdapterInfrastructure.ts";
import * as ProviderRegistry from "../provider/ProviderRegistry.ts";
import { wireJson } from "./OrtresdAcpSessions.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";

/**
 * This server keeps the provider instances of the threads that ortresd runs: it probes them and
 * signs them in. ortresd gets them here and runs their sessions (node_instances.rs).
 */

/** The drivers whose sessions ortresd can run. It gets the launch input of no other. */
const RUNNABLE_DRIVERS: ReadonlySet<DriverKind> = new Set([
  ProviderDriverKind.make("acpRegistry"),
  ProviderDriverKind.make("codex"),
  ProviderDriverKind.make("claudeAgent"),
  ProviderDriverKind.make("opencode"),
  ProviderDriverKind.make("kiro"),
  ProviderDriverKind.make("grok"),
  ProviderDriverKind.make("fx"),
  ProviderDriverKind.make("pi"),
  ProviderDriverKind.make("omp"),
  ProviderDriverKind.make("cursor"),
  ProviderDriverKind.make("muse"),
]);

export const isRunnable = (driver: DriverKind) => RUNNABLE_DRIVERS.has(driver);

type Registry = ProviderInstanceRegistry.ProviderInstanceRegistry["Service"];
type Auth = ProviderAuthService.ProviderAuthService["Service"];
interface Providers {
  readonly instances: Registry;
  readonly auth: Auth;
}

/**
 * The providers are built above `layerVcs`, where ortresd's requests are served. `layerVcs`
 * provides this service empty and `layerRegister`, next to the runtime, fills it.
 */
export class OrtresdProviderInstances extends Context.Service<
  OrtresdProviderInstances,
  {
    readonly register: (providers: Providers) => Effect.Effect<void>;
    /** Dies while nothing is registered. */
    readonly providers: Effect.Effect<Providers>;
  }
>()("ortres/ortresd/OrtresdProviderInstances") {}

export const layer = Layer.sync(OrtresdProviderInstances, () => {
  let registered: Providers | null = null;
  return {
    register: Effect.fn("OrtresdProviderInstances.register")(function* (providers: Providers) {
      yield* Effect.sync(() => {
        registered = providers;
      });
    }),
    providers: Effect.suspend(() =>
      registered === null
        ? Effect.die("The provider instances are not registered yet")
        : Effect.succeed(registered),
    ),
  };
});

export const layerRegister = Layer.effectDiscard(
  Effect.gen(function* () {
    const registered = yield* OrtresdProviderInstances;
    yield* registered.register({
      instances: yield* ProviderInstanceRegistry.ProviderInstanceRegistry,
      auth: yield* ProviderAuthService.ProviderAuthService,
    });
  }),
);

const encodeProvider = Schema.encodeEffect(ServerProvider);

const wireInstance = Effect.fnUntraced(function* (instance: ProviderInstance) {
  const { auth, cursorSessions, launch } = instance;
  return wireJson({
    instanceId: instance.instanceId,
    driver: instance.driverKind,
    displayName: instance.displayName,
    accentColor: instance.accentColor,
    enabled: instance.enabled,
    continuationKey: instance.continuationIdentity.continuationKey,
    credentialBinding: auth?.credentialBinding,
    cursorCatalog: cursorSessions?.catalog(),
    snapshot: yield* instance.snapshot.getSnapshot.pipe(Effect.flatMap(encodeProvider)),
    ...(isRunnable(instance.driverKind) ? launch : {}),
  });
});

/** Sends every instance as it is now. ortresd ignores an older revision that arrives late. */
const makeSend = Effect.gen(function* () {
  const registry = yield* ProviderInstanceRegistry.ProviderInstanceRegistry;
  const shown = yield* ProviderRegistry.ProviderRegistry;
  const ortresd = yield* OrtresdInternal.OrtresdThreadCalls;
  let revision = 0;
  return Effect.gen(function* () {
    const current = ++revision;
    const instances = yield* Effect.forEach(yield* registry.listInstances, wireInstance);
    const providers = yield* Effect.forEach(yield* shown.getProviders, (provider) =>
      Effect.map(encodeProvider(provider), wireJson),
    );
    yield* ortresd["internal.orchestration.instances"]({
      revision: current,
      instances,
      providers,
    });
  });
});

/**
 * Sends the instances once before it returns, then after each change of them or of their status
 * for as long as the scope lives.
 */
export const follow = Effect.gen(function* () {
  const registry = yield* ProviderInstanceRegistry.ProviderInstanceRegistry;
  const shown = yield* ProviderRegistry.ProviderRegistry;
  const send = yield* makeSend;
  // Before the first send, so that no change falls between them.
  const changes = yield* registry.subscribeChanges;
  yield* send;
  const statusChanges = Effect.map(registry.listInstances, (instances) =>
    Stream.mergeAll(
      instances.map(({ snapshot }) => Stream.map(snapshot.streamChanges, () => undefined)),
      { concurrency: "unbounded" },
    ),
  );
  yield* Stream.concat(Stream.succeed(undefined), Stream.fromSubscription(changes)).pipe(
    Stream.switchMap(() => Stream.concat(Stream.succeed(undefined), Stream.unwrap(statusChanges))),
    Stream.merge(Stream.map(shown.streamChanges, () => undefined)),
    // Changes that come while one is sent are sent together.
    Stream.buffer({ capacity: 1, strategy: "sliding" }),
    Stream.runForEach(() =>
      send.pipe(
        Effect.catchCause((cause) =>
          Effect.logError("ortresd did not get the changed provider instances", { cause }),
        ),
      ),
    ),
    Effect.forkScoped,
  );
});

const decodeInstance = Schema.decodeUnknownEffect(
  Schema.Struct({ instanceId: ProviderInstanceId }),
);
const decodeCommand = Schema.decodeUnknownEffect(
  Schema.Struct({
    instanceId: ProviderInstanceId,
    text: Schema.String,
    hasAttachments: Schema.Boolean,
    sentByPerson: Schema.Boolean,
  }),
);
const decodeWorker = Schema.decodeUnknownEffect(
  Schema.Struct({ worker: Schema.Literals(["cursor", "muse"]) }),
);
const decodeAntigravity = Schema.decodeUnknownEffect(
  Schema.Union([
    Schema.Struct({ op: Schema.Literal("defaultModel"), instanceId: ProviderInstanceId }),
    Schema.Struct({
      op: Schema.Literal("started"),
      instanceId: ProviderInstanceId,
      cwd: Schema.String,
      started: Schema.Unknown,
    }),
    Schema.Struct({
      op: Schema.Literal("configOptions"),
      instanceId: ProviderInstanceId,
      configOptions: Schema.Array(Schema.Unknown),
    }),
    Schema.Struct({
      op: Schema.Literal("availableCommands"),
      instanceId: ProviderInstanceId,
      cwd: Schema.String,
      commands: Schema.Array(Schema.Unknown),
    }),
    Schema.Struct({ op: Schema.Literal("authRequired"), instanceId: ProviderInstanceId }),
    Schema.Struct({
      op: Schema.Literal("installation"),
      instanceId: ProviderInstanceId,
      binaryPath: Schema.optional(Schema.String),
    }),
    Schema.Struct({ op: Schema.Literal("authState"), instanceId: ProviderInstanceId }),
    Schema.Struct({ op: Schema.Literal("waitForAuthIdle"), instanceId: ProviderInstanceId }),
    Schema.Struct({ op: Schema.Literal("modelCatalog"), instanceId: ProviderInstanceId }),
    Schema.Struct({ op: Schema.Literal("refreshModelCatalog"), instanceId: ProviderInstanceId }),
    Schema.Struct({ op: Schema.Literal("snapshot"), instanceId: ProviderInstanceId }),
  ]),
);

/** What ortresd asks before it starts a session or a turn. */
export const makeHandlers = Effect.gen(function* () {
  const registered = yield* OrtresdProviderInstances;
  const path = yield* Path.Path;
  const instanceOf = Effect.fnUntraced(function* (payload: unknown) {
    const { instanceId } = yield* decodeInstance(payload).pipe(Effect.orDie);
    const { instances } = yield* registered.providers;
    const instance = yield* instances.getInstance(instanceId);
    return instance ?? (yield* Effect.die("This provider instance is no longer available"));
  });
  return {
    orchestrationSignInChanging: Effect.fn("OrtresdProviderInstances.signInChanging")(function* (
      payload: unknown,
    ) {
      const instance = yield* instanceOf(payload);
      const { auth } = yield* registered.providers;
      return {
        changing: yield* instance.auth?.isChangingCredentials ?? Effect.succeed(false),
        stops: yield* auth.sessionStops(instance.instanceId),
      };
    }),
    orchestrationProviderRefresh: (payload: unknown) =>
      instanceOf(payload).pipe(
        Effect.flatMap(({ snapshot }) => snapshot.refresh),
        Effect.flatMap(encodeProvider),
        Effect.map(wireJson),
        Effect.orDie,
      ),
    orchestrationCursorKey: Effect.fn("OrtresdProviderInstances.cursorKey")(function* (
      payload: unknown,
    ) {
      const { cursorSessions } = yield* instanceOf(payload);
      if (cursorSessions === undefined) return yield* Effect.die("Not a Cursor instance");
      return yield* cursorSessions.apiKey.pipe(
        Effect.map((apiKey) => ({ apiKey })),
        Effect.catch((failure) => Effect.succeed({ refused: failure.detail })),
      );
    }),
    orchestrationAntigravity: Effect.fn("OrtresdProviderInstances.antigravity")(function* (
      payload: unknown,
    ) {
      const request = yield* decodeAntigravity(payload).pipe(Effect.orDie);
      const { antigravitySessions } = yield* instanceOf(payload);
      if (antigravitySessions === undefined)
        return yield* Effect.die("Not an Antigravity instance");
      switch (request.op) {
        case "defaultModel":
          return { defaultChatModel: yield* antigravitySessions.defaultChatModel };
        case "started":
          yield* antigravitySessions.started(request.started, request.cwd);
          return null;
        case "configOptions":
          yield* antigravitySessions.configOptionsUpdated(request.configOptions);
          return null;
        case "availableCommands":
          yield* antigravitySessions.availableCommandsUpdated(request.commands, request.cwd);
          return null;
        case "authRequired":
          yield* antigravitySessions.authRequired;
          return null;
        case "installation":
          return yield* antigravitySessions.installation(request.binaryPath);
        case "authState":
          return yield* antigravitySessions.authState;
        case "waitForAuthIdle":
          yield* antigravitySessions.waitForAuthIdle;
          return null;
        case "modelCatalog":
          return yield* antigravitySessions.modelCatalog;
        case "refreshModelCatalog":
          yield* antigravitySessions.refreshModelCatalog;
          return null;
        case "snapshot":
          return yield* antigravitySessions.snapshot;
      }
    }),
    orchestrationSdkWorker: Effect.fn("OrtresdProviderInstances.sdkWorker")(function* (
      payload: unknown,
    ) {
      const { worker } = yield* decodeWorker(payload).pipe(Effect.orDie);
      return yield* sdkWorkerLaunch(`__${worker}-sdk-worker`).pipe(
        Effect.provideService(Path.Path, path),
      );
    }),
    orchestrationPromptCommand: Effect.fn("OrtresdProviderInstances.promptCommand")(function* (
      payload: unknown,
    ) {
      const input = yield* decodeCommand(payload).pipe(Effect.orDie);
      const { auth } = yield* registered.providers;
      return yield* auth.tryHandlePromptCommand(input).pipe(
        Effect.map((handled) => ({ handled })),
        Effect.catch((failure) => Effect.succeed({ error: failure.detail })),
      );
    }),
  };
});
