import { assert, describe, it } from "@effect/vitest";
import {
  ProviderDriverKind,
  ProviderInstanceId,
  ProviderSetupError,
  type ServerProvider,
} from "@ortres/contracts";
import type { ProviderInstance } from "@ortres/provider-core/server/driver";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Layer from "effect/Layer";
import * as Path from "effect/Path";
import * as PubSub from "effect/PubSub";
import * as Queue from "effect/Queue";
import * as Stream from "effect/Stream";

import * as ProviderAuthService from "../provider/ProviderAuthService.ts";
import * as ProviderInstanceRegistry from "../provider/ProviderInstanceRegistry.ts";
import * as ProviderRegistry from "../provider/ProviderRegistry.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";
import * as OrtresdProviderInstances from "./OrtresdProviderInstances.ts";

const replay = ProviderInstanceId.make("replay");
const antigravityLaunch = {
  instanceId: replay,
  stateDir: "/state",
  authMethod: "api-key",
  apiKey: "scenario-key",
  gcpProject: "",
  gcpLocation: "",
  binaryPath: "",
  executablePath: "/node",
  isExecutable: false,
};
const codex = ProviderInstanceId.make("codex");
const cursor = ProviderInstanceId.make("cursor");
const noname = ProviderInstanceId.make("noname");

interface Sent {
  readonly revision: number;
  readonly instances: ReadonlyArray<Record<string, unknown>>;
  readonly providers: ReadonlyArray<ServerProvider>;
}

const setup = Effect.gen(function* () {
  const registryChanges = yield* PubSub.unbounded<void>();
  const statusChanges = yield* PubSub.unbounded<ServerProvider>();
  const shownChanges = yield* PubSub.unbounded<ReadonlyArray<ServerProvider>>();
  const sent = yield* Queue.unbounded<Sent>();
  let changing = false;
  const snapshotOf = (instanceId: ProviderInstanceId, driver: ProviderDriverKind) =>
    ({
      instanceId,
      driver,
      enabled: true,
      installed: true,
      version: "1.0.0",
      status: "ready",
      auth: { status: "unknown" },
      checkedAt: "2026-01-01T00:00:00.000Z",
      models: [],
      slashCommands: [],
      skills: [],
    }) as ServerProvider;
  const instance = (instanceId: ProviderInstanceId, kind: string) => {
    const driverKind = ProviderDriverKind.make(kind);
    const snapshot = snapshotOf(instanceId, driverKind);
    return {
      instanceId,
      driverKind,
      displayName: undefined,
      enabled: true,
      continuationIdentity: { driverKind, continuationKey: `${kind}:instance:${instanceId}` },
      auth: {
        credentialBinding: { owner: "provider", key: "shared" },
        isChangingCredentials: Effect.sync(() => changing),
      },
      launch: { environment: [{ name: "TOKEN", value: "launch-value" }], config: { a: 1 } },
      snapshot: {
        getSnapshot: Effect.succeed(snapshot),
        refresh: Effect.succeed({ ...snapshot, version: "2.0.0" }),
        streamChanges: Stream.fromPubSub(statusChanges),
      },
    } as unknown as ProviderInstance;
  };
  const antigravityLog: Array<string> = [];
  let instances = [
    {
      ...instance(replay, "acpRegistry"),
      antigravitySessions: {
        launch: {
          ...antigravityLaunch,
          environment: { HOME: "/user", UNSET: undefined },
        },
        processRefusal: Effect.sync(() =>
          changing ? { operation: "startProcess", detail: "Sign-in is in progress." } : null,
        ),
        defaultChatModel: Effect.succeed("gemini-3-pro"),
        supportsNativeGoals: Effect.succeed(true),
        started: (_started: unknown, cwd: string) =>
          Effect.sync(() => {
            antigravityLog.push(`started:${cwd}`);
          }),
        configOptionsUpdated: (configOptions: ReadonlyArray<unknown>) =>
          Effect.sync(() => {
            antigravityLog.push(`config:${configOptions.length}`);
          }),
        availableCommandsUpdated: (commands: ReadonlyArray<unknown>, cwd: string) =>
          Effect.sync(() => {
            antigravityLog.push(`commands:${cwd}:${commands.length}`);
          }),
        authRequired: Effect.sync(() => {
          antigravityLog.push("auth");
        }),
      },
    },
    instance(codex, "codex"),
    {
      ...instance(cursor, "cursor"),
      cursorSessions: {
        catalog: () => ({ models: [{ slug: "auto" }], sdkModels: [{ id: "auto" }] }),
        apiKey: Effect.suspend(() =>
          changing
            ? Effect.fail(
                new ProviderSetupError({
                  instanceId: cursor,
                  operation: "credentials",
                  detail: "Sign in with Cursor.",
                }),
              )
            : Effect.succeed("scenario-key"),
        ),
      },
    },
    instance(noname, "noname"),
  ];
  // Unlike the instance's own snapshot, it keeps the models of the last start.
  let shown: ReadonlyArray<ServerProvider> = [
    {
      ...snapshotOf(replay, ProviderDriverKind.make("acpRegistry")),
      models: [{ slug: "multi-turn", name: "Multi turn", isCustom: false, capabilities: null }],
    },
  ];
  const layerProviders = Layer.mergeAll(
    Layer.mock(ProviderRegistry.ProviderRegistry)({
      getProviders: Effect.sync(() => shown),
      streamChanges: Stream.fromPubSub(shownChanges),
    }),
    Layer.mock(ProviderInstanceRegistry.ProviderInstanceRegistry)({
      listInstances: Effect.sync(() => instances),
      listUnavailable: Effect.succeed([]),
      getInstance: (id) => Effect.sync(() => instances.find((it) => it.instanceId === id)),
      subscribeChanges: PubSub.subscribe(registryChanges),
    }),
    Layer.mock(ProviderAuthService.ProviderAuthService)({
      sessionStops: () => Effect.succeed(3),
      tryHandlePromptCommand: ({ instanceId, text }) =>
        text === "/broken"
          ? Effect.fail(
              new ProviderSetupError({ instanceId, operation: "logout", detail: "Could not stop" }),
            )
          : Effect.succeed(text === "/logout"),
    }),
    Layer.succeed(OrtresdInternal.OrtresdThreadCalls, {
      "internal.orchestration.instances": (input: Sent) =>
        Queue.offer(sent, input).pipe(Effect.as(null)),
    } as unknown as OrtresdInternal.OrtresdThreadCalls["Service"]),
  );
  const services = yield* Layer.build(
    OrtresdProviderInstances.layerRegister.pipe(
      Layer.provideMerge(OrtresdProviderInstances.layer),
      Layer.provideMerge(layerProviders),
    ),
  );
  return {
    services,
    sent,
    antigravityLog,
    changeStatus: PubSub.publish(
      statusChanges,
      snapshotOf(replay, ProviderDriverKind.make("acpRegistry")),
    ),
    remove: (id: ProviderInstanceId) =>
      Effect.suspend(() => {
        instances = instances.filter((it) => it.instanceId !== id);
        return PubSub.publish(registryChanges, undefined);
      }),
    show: (providers: ReadonlyArray<ServerProvider>) =>
      Effect.suspend(() => {
        shown = providers;
        return PubSub.publish(shownChanges, providers);
      }),
    startSignIn: Effect.sync(() => {
      changing = true;
    }),
  };
});

describe("OrtresdProviderInstances", () => {
  it.effect("sends the instances at once and after each change", () =>
    Effect.gen(function* () {
      const { services, sent, changeStatus, remove, show } = yield* setup;
      yield* OrtresdProviderInstances.follow.pipe(Effect.provide(services));
      const first = yield* Queue.take(sent);
      assert.deepStrictEqual(
        first.instances.map(({ instanceId, driver, config }) => ({ instanceId, driver, config })),
        [
          { instanceId: "replay", driver: "acpRegistry", config: { a: 1 } },
          { instanceId: "codex", driver: "codex", config: { a: 1 } },
          { instanceId: "cursor", driver: "cursor", config: { a: 1 } },
          { instanceId: "noname", driver: "noname", config: undefined },
        ],
      );
      // ortresd gets no secret that it has no use for.
      assert.notInclude(JSON.stringify(first.instances[3]), "launch-value");
      assert.deepStrictEqual(first.instances[2]!.cursorCatalog, {
        models: [{ slug: "auto" }],
        sdkModels: [{ id: "auto" }],
      });
      assert.deepStrictEqual(
        first.providers.map(({ models }) => models.map(({ slug }) => slug)),
        [["multi-turn"]],
      );

      const second = yield* Queue.take(sent);
      assert.isAbove(second.revision, first.revision);
      yield* remove(codex);
      let latest = yield* Queue.take(sent);
      while (latest.instances.length > 3) latest = yield* Queue.take(sent);
      assert.deepStrictEqual(
        latest.instances.map(({ instanceId }) => instanceId),
        ["replay", "cursor", "noname"],
      );
      yield* Effect.yieldNow;
      yield* changeStatus;
      const afterStatus = yield* Queue.take(sent);
      assert.isAbove(afterStatus.revision, latest.revision);
      yield* show([]);
      let afterShown = yield* Queue.take(sent);
      while (afterShown.providers.length > 0) afterShown = yield* Queue.take(sent);
    }).pipe(Effect.scoped),
  );

  it.effect("answers what ortresd asks before a session and a turn", () =>
    Effect.gen(function* () {
      const { services, startSignIn } = yield* setup;
      const handlers = yield* OrtresdProviderInstances.makeHandlers.pipe(
        Effect.provide(Layer.succeedContext(services).pipe(Layer.provideMerge(Path.layer))),
      );
      const signIn = handlers.orchestrationSignInChanging({ instanceId: replay });
      assert.deepStrictEqual(yield* signIn, {
        changing: false,
        refusesProcesses: false,
        stops: 3,
      });
      const key = handlers.orchestrationCursorKey({ instanceId: cursor });
      assert.deepStrictEqual(yield* key, { apiKey: "scenario-key" });
      yield* startSignIn;
      assert.deepStrictEqual(yield* key, { refused: "Sign in with Cursor." });
      const worker = yield* handlers.orchestrationSdkWorker({ worker: "cursor" });
      assert.strictEqual(worker.args.at(-1), "__cursor-sdk-worker");
      assert.deepStrictEqual(yield* signIn, {
        changing: true,
        refusesProcesses: true,
        stops: 3,
      });
      const gone = yield* Effect.exit(
        handlers.orchestrationSignInChanging({ instanceId: "removed" }),
      );
      assert.isTrue(Exit.isFailure(gone));

      const command = (text: string) =>
        handlers.orchestrationPromptCommand({
          instanceId: replay,
          text,
          hasAttachments: false,
          sentByPerson: true,
        });
      assert.deepStrictEqual(yield* command("/logout"), { handled: true });
      assert.deepStrictEqual(yield* command("hello"), { handled: false });
      assert.deepStrictEqual(yield* command("/broken"), { error: "Could not stop" });

      const refreshed = yield* handlers.orchestrationProviderRefresh({ instanceId: replay });
      assert.strictEqual((refreshed as { version: string }).version, "2.0.0");
    }).pipe(Effect.scoped),
  );

  it.effect("forwards Antigravity session hooks to the instance", () =>
    Effect.gen(function* () {
      const { services, antigravityLog, startSignIn } = yield* setup;
      const handlers = yield* OrtresdProviderInstances.makeHandlers.pipe(
        Effect.provide(Layer.succeedContext(services).pipe(Layer.provideMerge(Path.layer))),
      );
      assert.deepStrictEqual(
        yield* handlers.orchestrationAntigravity({ instanceId: replay, op: "defaultModel" }),
        { defaultChatModel: "gemini-3-pro" },
      );
      assert.deepStrictEqual(
        yield* handlers.orchestrationAntigravity({
          instanceId: replay,
          op: "started",
          cwd: "/work",
          started: { sessionId: "session-1" },
        }),
        null,
      );
      assert.deepStrictEqual(
        yield* handlers.orchestrationAntigravity({
          instanceId: replay,
          op: "configOptions",
          configOptions: [{ id: "model" }],
        }),
        null,
      );
      assert.deepStrictEqual(
        yield* handlers.orchestrationAntigravity({
          instanceId: replay,
          op: "availableCommands",
          cwd: "/work",
          commands: [{ name: "goal" }, { name: "compact" }],
        }),
        null,
      );
      assert.deepStrictEqual(
        yield* handlers.orchestrationAntigravity({ instanceId: replay, op: "authRequired" }),
        null,
      );
      const ask = (op: string) =>
        handlers.orchestrationAntigravity({ instanceId: replay, op }) as Effect.Effect<unknown>;
      assert.deepStrictEqual(yield* ask("launch"), {
        ...antigravityLaunch,
        environment: { HOME: "/user" },
      });
      assert.strictEqual(yield* ask("supportsNativeGoals"), true);
      assert.strictEqual(yield* ask("processRefusal"), null);
      assert.deepStrictEqual(antigravityLog, [
        "started:/work",
        "config:1",
        "commands:/work:2",
        "auth",
      ]);
      yield* startSignIn;
      assert.deepStrictEqual(yield* ask("processRefusal"), {
        operation: "startProcess",
        detail: "Sign-in is in progress.",
      });
      const gone = yield* Effect.exit(
        handlers.orchestrationAntigravity({ instanceId: "removed", op: "authRequired" }),
      );
      assert.isTrue(Exit.isFailure(gone));
    }).pipe(Effect.scoped),
  );

  it.effect("dies while nothing is registered", () =>
    Effect.gen(function* () {
      const empty = yield* Layer.build(OrtresdProviderInstances.layer);
      const registered = Context.get(empty, OrtresdProviderInstances.OrtresdProviderInstances);
      assert.isTrue(Exit.isFailure(yield* Effect.exit(registered.providers)));
    }).pipe(Effect.scoped),
  );
});
