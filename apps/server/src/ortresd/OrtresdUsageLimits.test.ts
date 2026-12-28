import { assert, it } from "@effect/vitest";
import {
  DEFAULT_SERVER_SETTINGS,
  SecretProviderId,
  SecretProviderKind,
  type ServerSettings,
  ServerSettingsError,
  UsageLimitSourceError,
  UsageLimitSourceId,
  type UsageLimitSourceSnapshot,
} from "@ortres/contracts";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Logger from "effect/Logger";
import * as PubSub from "effect/PubSub";
import * as Queue from "effect/Queue";
import * as Stream from "effect/Stream";
import { TestClock } from "effect/testing";
import { type Rpc, type RpcGroup, RpcTest } from "effect/rpc";

import * as Settings from "../serverSettings.ts";
import * as UsageLimitSources from "../usage/UsageLimitSources.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";
import * as OrtresdInternalTestkit from "./OrtresdInternalTestkit.ts";
import * as OrtresdUsageLimits from "./OrtresdUsageLimits.ts";
import type { OrtresdUsageLimitsRpcs } from "./OrtresdUsageLimitsRpcs.ts";

const hub = UsageLimitSourceId.make("hub");
const source = {
  kind: "cliproxy",
  url: "http://127.0.0.1:1234",
  managementKey: "made-up-key",
  enabled: true,
} as const;
const provider = {
  kind: SecretProviderKind.make("onepassword"),
  label: "Team vault",
  config: { account: "example" },
};
const saved: ServerSettings = {
  ...DEFAULT_SERVER_SETTINGS,
  usageLimitSources: { [hub]: source },
  secretProviders: { [SecretProviderId.make("vault")]: provider },
};
// ortresd's resolver reads the keys that are references, so it needs the providers whole.
const sent = {
  usageLimitSources: { hub: source },
  providerHealthRefreshIntervalMs: 300_000,
  secretProviders: { vault: provider },
};
const snapshot = (label: string): UsageLimitSourceSnapshot => ({
  id: hub,
  kind: "cliproxy",
  label,
  checkedAt: "2026-01-01T00:00:00.000Z",
  accounts: [],
});
const credit = { sourceId: hub, accountId: "a.json", creditId: "c" };

type Handlers = {
  readonly [
    Current in RpcGroup.Rpcs<typeof OrtresdUsageLimitsRpcs> as Current["_tag"]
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
          "internal.usageLimits.settings": () => Effect.succeed(null),
          ...handlers,
        }),
      ),
    ),
  );

const makeSources = (handlers: Handlers, changes: PubSub.PubSub<ServerSettings>) =>
  Layer.build(
    OrtresdUsageLimits.layerProxy.pipe(
      Layer.provide(layerOrtresd(handlers)),
      Layer.provide(
        Layer.mock(Settings.ServerSettingsService)({
          getSettings: Effect.succeed(saved),
          subscribeChanges: Effect.map(PubSub.subscribe(changes), Stream.fromSubscription),
        }),
      ),
    ),
  ).pipe(Effect.map(Context.get(UsageLimitSources.UsageLimitSources)));

it.effect("sends the settings with the sources' keys, again after a change, and logs no key", () =>
  Effect.gen(function* () {
    const payloads = yield* Queue.unbounded<unknown>();
    const changes = yield* PubSub.unbounded<ServerSettings>();
    const logged: Array<string> = [];
    const logger = Logger.make((entry) => {
      logged.push(Logger.formatLogFmt.log(entry));
    });
    let lost = 1;
    yield* makeSources(
      {
        "internal.usageLimits.settings": ({ settings }) =>
          Effect.suspend(() => {
            if (lost-- > 0) return Effect.die(`not up yet: ${source.managementKey}`);
            return Queue.offer(payloads, settings).pipe(Effect.as(null));
          }),
      },
      changes,
    ).pipe(Effect.provide(Logger.layer([logger])));
    yield* TestClock.adjust("2 seconds");
    assert.deepStrictEqual(yield* Queue.take(payloads), sent);
    yield* PubSub.publish(changes, saved);
    assert.deepStrictEqual(yield* Queue.take(payloads), sent);
    assert.include(logged.join("\n"), "Could not send the usage limit sources' settings");
    assert.notInclude(logged.join("\n"), source.managementKey);
  }).pipe(Effect.scoped),
);

it.effect("gives ortresd the settings now, and null when they cannot be read", () =>
  Effect.gen(function* () {
    const read = (getSettings: Effect.Effect<ServerSettings, ServerSettingsError>) =>
      OrtresdUsageLimits.makeHandlers.pipe(
        Effect.flatMap((handlers) => handlers.usageLimitSettings({})),
        Effect.provide(Layer.mock(Settings.ServerSettingsService)({ getSettings })),
      );
    assert.deepStrictEqual(yield* read(Effect.succeed(saved)), sent);
    const unread = new ServerSettingsError({
      settingsPath: "settings.json",
      operation: "read-file",
    });
    assert.isNull(yield* read(Effect.fail(unread)));
  }),
);

it.effect("reads the sources in ortresd, and keeps what it knew when no answer comes", () =>
  Effect.gen(function* () {
    const changes = yield* PubSub.unbounded<ServerSettings>();
    let isUp = true;
    let label = "Known";
    const answer = Effect.suspend(() =>
      isUp ? Effect.succeed([snapshot(label)]) : Effect.die("gone"),
    );
    const sources = yield* makeSources(
      {
        "internal.usageLimits.current": () => answer,
        "internal.usageLimits.refresh": () =>
          Effect.sync(() => {
            label = "Read again";
          }).pipe(Effect.andThen(answer)),
      },
      changes,
    );
    assert.deepStrictEqual(yield* sources.current, [snapshot("Known")]);
    yield* sources.refresh;
    isUp = false;
    assert.deepStrictEqual(yield* sources.current, [snapshot("Read again")]);
    yield* sources.refresh;
    assert.deepStrictEqual(yield* sources.current, [snapshot("Read again")]);
  }).pipe(Effect.scoped),
);

it.effect("follows the snapshots again after the stream broke", () =>
  Effect.gen(function* () {
    const changes = yield* PubSub.unbounded<ServerSettings>();
    let subscriptions = 0;
    const sources = yield* makeSources(
      {
        "internal.usageLimits.changes": () =>
          Stream.suspend(() => {
            subscriptions += 1;
            return subscriptions === 1
              ? Stream.concat(Stream.make([snapshot("First")]), Stream.die("broken"))
              : Stream.make([snapshot("First")], [snapshot("Second")]);
          }),
      },
      changes,
    );
    const seen = yield* Queue.unbounded<string>();
    yield* sources.streamChanges.pipe(
      Stream.runForEach((snapshots) => Queue.offer(seen, snapshots[0]!.label)),
      Effect.forkScoped,
    );
    assert.strictEqual(yield* Queue.take(seen), "First");
    yield* TestClock.adjust("1 second");
    assert.strictEqual(yield* Queue.take(seen), "Second");
  }).pipe(Effect.scoped),
);

it.effect("redeems a credit in ortresd once, and says so when the outcome is unknown", () =>
  Effect.gen(function* () {
    const changes = yield* PubSub.unbounded<ServerSettings>();
    const asked: Array<unknown> = [];
    let answer: Effect.Effect<{ readonly outcome: "reset" }, UsageLimitSourceError> =
      Effect.succeed({ outcome: "reset" });
    const sources = yield* makeSources(
      {
        "internal.usageLimits.consume": (input) => {
          asked.push(input);
          return answer;
        },
      },
      changes,
    );
    assert.deepStrictEqual(yield* sources.consumeResetCredit(credit), { outcome: "reset" });
    assert.deepStrictEqual(asked, [credit]);
    answer = Effect.fail(new UsageLimitSourceError({ detail: "No management key configured." }));
    const refused = yield* Effect.flip(sources.consumeResetCredit(credit));
    assert.strictEqual(refused.detail, "No management key configured.");
    answer = Effect.die("gone");
    const unanswered = yield* Effect.flip(sources.consumeResetCredit(credit));
    assert.instanceOf(unanswered, UsageLimitSourceError);
    assert.match(unanswered.detail, /did not say whether the credit was redeemed/);
    assert.lengthOf(asked, 3);
  }).pipe(Effect.scoped),
);
