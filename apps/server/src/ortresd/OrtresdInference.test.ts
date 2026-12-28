import { assert, it } from "@effect/vitest";
import * as NodeServices from "@effect/platform-node/NodeServices";
import {
  DEFAULT_SERVER_SETTINGS,
  InferenceServerId,
  type InferenceServerSnapshot,
  SecretProviderId,
  SecretProviderKind,
  type ServerSettings,
  ServerSettingsError,
  ThreadId,
} from "@ortres/contracts";
import * as Context from "effect/Context";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Fiber from "effect/Fiber";
import * as Layer from "effect/Layer";
import * as PubSub from "effect/PubSub";
import * as Queue from "effect/Queue";
import * as Scope from "effect/Scope";
import * as Stream from "effect/Stream";
import { TestClock } from "effect/testing";
import { type Rpc, type RpcGroup, RpcTest } from "effect/rpc";

import * as ServerConfig from "../config.ts";
import * as InferenceAdmission from "../inference/InferenceAdmission.ts";
import * as InferenceImageChecks from "../inference/InferenceImageChecks.ts";
import * as InferenceServerRegistry from "../inference/InferenceServerRegistry.ts";
import * as Settings from "../serverSettings.ts";
import * as OrtresdInference from "./OrtresdInference.ts";
import type { OrtresdInferenceRpcs } from "./OrtresdInferenceRpcs.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";
import * as OrtresdInternalTestkit from "./OrtresdInternalTestkit.ts";

const gpu = InferenceServerId.make("gpu");
const saved: ServerSettings = {
  ...DEFAULT_SERVER_SETTINGS,
  inferenceServers: {
    [gpu]: { baseUrl: "http://127.0.0.1:1234/v1", apiKey: "fake-key", enabled: true },
  },
  secretProviders: {
    [SecretProviderId.make("vault")]: {
      kind: SecretProviderKind.make("onepassword"),
      label: "Team vault",
      config: { account: "not-for-ortresd" },
    },
  },
};
const sent = {
  inferenceServers: {
    gpu: { baseUrl: "http://127.0.0.1:1234/v1", apiKey: "fake-key", enabled: true },
  },
  providerHealthRefreshIntervalMs: 300_000,
  secretProviders: { vault: { label: "Team vault" } },
};
const snapshot = (displayName: string): InferenceServerSnapshot => ({
  id: gpu,
  displayName,
  baseUrl: "http://127.0.0.1:1234/v1",
  enabled: true,
  status: "ready",
  checkedAt: "2026-01-01T00:00:00.000Z",
  models: [],
});

type Handlers = {
  readonly [
    Current in RpcGroup.Rpcs<typeof OrtresdInferenceRpcs> as Current["_tag"]
  ]?: Rpc.ToHandlerFn<Current, never>;
};

const layerOrtresd = (handlers: Handlers) =>
  Layer.effect(
    OrtresdInternal.OrtresdInternal,
    RpcTest.makeClient(OrtresdInternal.OrtresdInternalRpcs, { disableFatalDefects: true }).pipe(
      Effect.provide(
        OrtresdInternal.OrtresdInternalRpcs.toLayer({
          ...OrtresdInternalTestkit.tableDeferrals,
          ...OrtresdInternalTestkit.vcsDeferrals,
          "internal.inference.settings": () => Effect.succeed(null),
          ...handlers,
        }),
      ),
    ),
  );

const layerSettings = (changes: PubSub.PubSub<ServerSettings>, read = Effect.succeed(saved)) =>
  Layer.mock(Settings.ServerSettingsService)({
    getSettings: read,
    subscribeChanges: Effect.map(PubSub.subscribe(changes), Stream.fromSubscription),
  });

const layerConfig = ServerConfig.layerTest(process.cwd(), { prefix: "ortres-inference-" }).pipe(
  Layer.provideMerge(NodeServices.layer),
);

const makeRegistry = (handlers: Handlers, changes: PubSub.PubSub<ServerSettings>) =>
  Layer.build(
    OrtresdInference.layerRegistryProxy.pipe(
      Layer.provide(layerOrtresd(handlers)),
      Layer.provide(layerSettings(changes)),
      Layer.provideMerge(layerConfig),
    ),
  );

it.effect("sends the settings with the servers' keys, and again after a change", () =>
  Effect.gen(function* () {
    const payloads = yield* Queue.unbounded<{ cacheDir: string; settings: unknown }>();
    const changes = yield* PubSub.unbounded<ServerSettings>();
    let lost = 1;
    const context = yield* makeRegistry(
      {
        "internal.inference.settings": (payload) =>
          Effect.suspend(() => {
            if (lost-- > 0) return Effect.die("not up yet");
            return Queue.offer(payloads, payload).pipe(Effect.as(null));
          }),
      },
      changes,
    );
    yield* TestClock.adjust("2 seconds");
    const { providerStatusCacheDir } = yield* ServerConfig.ServerConfig.pipe(
      Effect.provide(context),
    );
    const first = yield* Queue.take(payloads);
    assert.deepStrictEqual(first, { cacheDir: providerStatusCacheDir, settings: sent });
    yield* PubSub.publish(changes, saved);
    assert.deepStrictEqual((yield* Queue.take(payloads)).settings, sent);
  }).pipe(Effect.scoped),
);

it.effect("gives ortresd the settings now, and null when they cannot be read", () =>
  Effect.gen(function* () {
    const changes = yield* PubSub.unbounded<ServerSettings>();
    const handlers = yield* OrtresdInference.makeHandlers.pipe(
      Effect.provide(layerSettings(changes)),
    );
    assert.deepStrictEqual(yield* handlers.inferenceSettings({}), sent);
    const unread = yield* OrtresdInference.makeHandlers.pipe(
      Effect.provide(
        Layer.mock(Settings.ServerSettingsService)({
          getSettings: Effect.fail(
            new ServerSettingsError({ settingsPath: "settings.json", operation: "read-file" }),
          ),
        }),
      ),
    );
    assert.isNull(yield* unread.inferenceSettings({}));
  }),
);

it.effect("reads and probes in ortresd, and keeps what it knew when no answer comes", () =>
  Effect.gen(function* () {
    const changes = yield* PubSub.unbounded<ServerSettings>();
    const asked: Array<unknown> = [];
    let isUp = true;
    const answer = (name: string) =>
      Effect.suspend(() => (isUp ? Effect.succeed([snapshot(name)]) : Effect.die("gone")));
    const context = yield* makeRegistry(
      {
        "internal.inference.current": () => answer("Known"),
        "internal.inference.refresh": (payload) =>
          Effect.sync(() => asked.push(payload)).pipe(Effect.andThen(answer("Probed"))),
      },
      changes,
    );
    yield* Effect.gen(function* () {
      const registry = yield* InferenceServerRegistry.InferenceServerRegistry;
      assert.deepStrictEqual(yield* registry.current, [snapshot("Known")]);
      assert.deepStrictEqual(yield* registry.refresh(gpu), [snapshot("Probed")]);
      yield* registry.refresh();
      assert.deepStrictEqual(asked, [{ id: "gpu" }, {}]);
      isUp = false;
      assert.deepStrictEqual(yield* registry.current, [snapshot("Probed")]);
      assert.deepStrictEqual(yield* registry.refresh(), [snapshot("Probed")]);
    }).pipe(Effect.provide(context));
  }).pipe(Effect.scoped),
);

it.effect("follows the snapshots again after the stream broke", () =>
  Effect.gen(function* () {
    const changes = yield* PubSub.unbounded<ServerSettings>();
    let subscriptions = 0;
    const context = yield* makeRegistry(
      {
        "internal.inference.changes": () =>
          Stream.suspend(() => {
            subscriptions += 1;
            return subscriptions === 1
              ? Stream.concat(Stream.make([snapshot("First")]), Stream.die("broken"))
              : Stream.make([snapshot("First")], [snapshot("Second")]);
          }),
      },
      changes,
    );
    yield* Effect.gen(function* () {
      const registry = yield* InferenceServerRegistry.InferenceServerRegistry;
      const seen = yield* Queue.unbounded<string>();
      yield* registry.streamChanges.pipe(
        Stream.runForEach((snapshots) => Queue.offer(seen, snapshots[0]!.displayName)),
        Effect.forkScoped,
      );
      assert.strictEqual(yield* Queue.take(seen), "First");
      yield* TestClock.adjust("1 second");
      assert.strictEqual(yield* Queue.take(seen), "Second");
    }).pipe(Effect.provide(context));
  }).pipe(Effect.scoped),
);

const makeAdmission = (handlers: Handlers) =>
  Layer.build(
    OrtresdInference.layerAdmissionProxy.pipe(Layer.provide(layerOrtresd(handlers))),
  ).pipe(Effect.map(Context.get(InferenceAdmission.InferenceAdmission)));

it.effect("holds a slot of ortresd's queue until its scope closes", () =>
  Effect.gen(function* () {
    const asked: Array<unknown> = [];
    const free = yield* Deferred.make<void>();
    const granted = yield* Deferred.make<void>();
    const admission = yield* makeAdmission({
      "internal.inference.admit": (ticket) => {
        asked.push(ticket);
        return Stream.concat(
          Stream.fromEffect(Deferred.await(granted).pipe(Effect.as(null))),
          Stream.never,
        ).pipe(Stream.ensuring(Deferred.succeed(free, undefined)));
      },
    });
    const scope = yield* Scope.make();
    const ticket = { serverId: gpu, purpose: "scheduled", threadId: undefined } as const;
    const admitting = yield* admission
      .admit(ticket)
      .pipe(Scope.provide(scope), Effect.forkChild({ startImmediately: true }));
    yield* Effect.yieldNow;
    assert.isUndefined(admitting.pollUnsafe());
    yield* Deferred.succeed(granted, undefined);
    yield* Fiber.join(admitting);
    assert.deepStrictEqual(asked, [{ serverId: "gpu", purpose: "scheduled" }]);
    assert.isFalse(yield* Deferred.isDone(free));
    yield* Scope.close(scope, Exit.void);
    yield* Deferred.await(free);
  }).pipe(Effect.scoped),
);

it.effect("refuses a request ortresd gives no slot", () =>
  Effect.gen(function* () {
    const ticket = { serverId: gpu, purpose: "interactive", threadId: ThreadId.make("t") } as const;
    const full = yield* makeAdmission({
      "internal.inference.admit": () =>
        Stream.fail({
          _tag: "InferenceAdmissionError",
          reason: "queue_full",
          message: "64 requests are already waiting for this inference server.",
        }),
    });
    const refused = yield* Effect.flip(full.admit(ticket));
    assert.instanceOf(refused, InferenceAdmission.InferenceAdmissionError);
    assert.strictEqual(refused.reason, "queue_full");
    const gone = yield* makeAdmission({
      "internal.inference.admit": () => Stream.die("gone"),
    });
    const unanswered = yield* Effect.flip(gone.admit(ticket));
    assert.match(unanswered.message, /did not answer/);
  }).pipe(Effect.scoped),
);

it.effect("checks images in ortresd, and finds nothing out when it does not answer", () =>
  Effect.gen(function* () {
    const found = { outcome: "supported", detail: "It named the colours." } as const;
    let isUp = true;
    const checks = yield* Layer.build(
      OrtresdInference.layerImageChecksProxy.pipe(
        Layer.provide(
          layerOrtresd({
            "internal.inference.checkImages": () =>
              Effect.suspend(() => (isUp ? Effect.succeed(found) : Effect.die("gone"))),
          }),
        ),
      ),
    ).pipe(Effect.map(Context.get(InferenceImageChecks.InferenceImageChecks)));
    const input = { serverId: gpu, model: "qwen3" };
    assert.deepStrictEqual(yield* checks.check(input), found);
    isUp = false;
    assert.strictEqual((yield* checks.check(input)).outcome, "unknown");
  }).pipe(Effect.scoped),
);
