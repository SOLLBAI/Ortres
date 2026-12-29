import { assert, it } from "@effect/vitest";
import { ProviderDriverKind, ProviderInstanceId, type ServerProvider } from "@ortres/contracts";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Queue from "effect/Queue";
import * as Stream from "effect/Stream";

import * as PairingGrantStore from "../auth/PairingGrantStore.ts";
import * as SessionStore from "../auth/SessionStore.ts";
import * as EnvironmentTheme from "../environmentTheme.ts";
import { GitManager } from "../git/GitManager.ts";
import * as Keybindings from "../keybindings.ts";
import * as ProviderInstanceRegistry from "../provider/ProviderInstanceRegistry.ts";
import * as ProviderRegistry from "../provider/ProviderRegistry.ts";
import * as PullRequestService from "../pullRequest/PullRequestService.ts";
import * as DesktopHostChannel from "../resourceMonitor/DesktopHostChannel.ts";
import * as Settings from "../serverSettings.ts";
import { VcsStatusBroadcaster } from "../vcs/VcsStatusBroadcaster.ts";
import * as OrtresdHostFeeds from "./OrtresdHostFeeds.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";

const provider: ServerProvider = {
  instanceId: ProviderInstanceId.make("codex"),
  driver: ProviderDriverKind.make("codex"),
  enabled: true,
  installed: true,
  version: "1.0.0",
  status: "ready",
  auth: { status: "authenticated" },
  checkedAt: "2026-01-01T00:00:00.000Z",
  models: [],
  slashCommands: [],
  skills: [],
};
const scanned: ServerProvider = {
  ...provider,
  workspaceSnapshots: [
    { cwd: "/w", checkedAt: provider.checkedAt, slashCommands: [], skills: [] },
  ],
};

/** The providers are `current`, and then what `changes` holds. */
const layerServerConfig = (current: ServerProvider, changes: ReadonlyArray<ServerProvider>) =>
  Layer.mergeAll(
    Layer.mock(Keybindings.Keybindings)({ subscribeChanges: Effect.succeed(Stream.never) }),
    Layer.mock(EnvironmentTheme.EnvironmentThemeService)({ streamChanges: Stream.make([]) }),
    Layer.mock(ProviderInstanceRegistry.ProviderInstanceRegistry)({
      listInstances: Effect.succeed([
        { instanceId: provider.instanceId, snapshotForCwd: () => Effect.succeed(provider) } as never,
      ]),
    }),
    Layer.mock(ProviderRegistry.ProviderRegistry)({
      getProviders: Effect.succeed([current]),
      streamChanges: Stream.fromIterable(changes.map((change) => [change])),
    }),
  );

it.effect("tells ortresd of the changes it follows, once for each id, until it stops", () =>
  Effect.gen(function* () {
    const told = yield* Queue.unbounded<unknown>();
    const keys = yield* Queue.unbounded<{ host: string; repository: string; number: number }>();
    const key = { host: "github.com", repository: "o/r", number: 7 };
    let subscriptions = 0;
    let ends = 0;
    let follows = true;
    const layerServices = Layer.mergeAll(
      Layer.mock(OrtresdInternal.OrtresdThreadCalls)({
        "internal.orchestration.hostEvent": (event: unknown) =>
          Queue.offer(told, event).pipe(Effect.map(() => follows)),
      } as never),
      Layer.mock(PullRequestService.PullRequestService)({
        subscribeStateChanges: Effect.gen(function* () {
          subscriptions += 1;
          yield* Effect.addFinalizer(() => Effect.sync(() => (ends += 1)));
          return Stream.fromQueue(keys) as never;
        }),
        changes: () => Stream.make(undefined),
      }),
      Layer.mock(GitManager)({}),
      layerServerConfig(provider, []),
      Layer.mock(VcsStatusBroadcaster)({
        streamBranchChanges: Stream.make(
          { cwd: "/one", refName: "main" },
          { cwd: "/two", refName: null },
        ),
      }),
      Settings.layerTest(),
      DesktopHostChannel.layerTest(),
      Layer.mock(PairingGrantStore.PairingGrantStore)({}),
      Layer.mock(SessionStore.SessionStore)({ cookieName: "test", legacyCookieName: undefined }),
    );
    yield* Effect.gen(function* () {
      const handlers = yield* OrtresdHostFeeds.makeHandlers;
      const follow = { id: "states", feed: { topic: "pullRequestStates" } };
      yield* handlers.orchestrationFollow(follow);
      yield* handlers.orchestrationFollow(follow);
      yield* Queue.offer(keys, key);
      assert.deepEqual(yield* Queue.take(told), { id: "states", value: key, ended: false });
      assert.strictEqual(subscriptions, 1);
      yield* handlers.orchestrationUnfollow({ id: "states" });
      assert.strictEqual(ends, 1);

      const reference = { projectId: "project-1", repository: "o/r", number: 7 };
      const feed = { topic: "pullRequestChanges", reference };
      yield* handlers.orchestrationFollow({ id: "changes", feed });
      assert.deepEqual(yield* Queue.take(told), { id: "changes", value: null, ended: false });
      assert.deepEqual(yield* Queue.take(told), { id: "changes", value: null, ended: true });

      // Told although no report came yet, so that ortresd knows it hears the next one.
      yield* handlers.orchestrationFollow({ id: "desktop", feed: { topic: "desktopUpdates" } });
      assert.deepEqual(yield* Queue.take(told), { id: "desktop", value: null, ended: false });
      assert.deepEqual(yield* Queue.take(told), { id: "desktop", value: null, ended: true });

      follows = false;
      yield* handlers.orchestrationFollow({ id: "old", feed: { topic: "branches" } });
      const branch = { cwd: "/one", refName: "main" };
      assert.deepEqual(yield* Queue.take(told), { id: "old", value: branch, ended: false });
      assert.deepEqual(yield* Queue.take(told), { id: "old", value: null, ended: true });
    }).pipe(Effect.provide(layerServices));
  }).pipe(Effect.scoped),
);

it.effect("tells ortresd of the server config: first the providers, then what differs", () =>
  Effect.gen(function* () {
    const told = yield* Queue.unbounded<{ readonly value: Record<string, unknown> | null }>();
    const layerServices = Layer.mergeAll(
      Layer.mock(OrtresdInternal.OrtresdThreadCalls)({
        "internal.orchestration.hostEvent": (event: never) =>
          Queue.offer(told, event).pipe(Effect.as(true)),
      } as never),
      Layer.mock(PullRequestService.PullRequestService)({}),
      Layer.mock(GitManager)({}),
      Layer.mock(VcsStatusBroadcaster)({}),
      Settings.layerTest(),
      DesktopHostChannel.layerTest(),
      Layer.mock(PairingGrantStore.PairingGrantStore)({}),
      Layer.mock(SessionStore.SessionStore)({ cookieName: "test", legacyCookieName: undefined }),
      // A new cwd snapshot is no change to a client that fetches its own.
      layerServerConfig(scanned, [provider, { ...provider, enabled: false }]),
    );
    yield* Effect.gen(function* () {
      const handlers = yield* OrtresdHostFeeds.makeHandlers;
      const feed = {
        topic: "serverConfig",
        workspaceSnapshots: false,
        catalogs: true,
        environmentThemes: true,
        client: { secretReferences: true, httpUsageLimitSources: true },
      };
      yield* handlers.orchestrationFollow({ id: "config", feed });
      const { value: ready } = yield* Queue.take(told);
      assert.strictEqual(ready?.type, "ready");
      assert.deepEqual(ready?.providers, [provider]);
      const digests = (ready?.catalogs as Record<string, ReadonlyArray<string>>).codex;
      assert.strictEqual(new Set(digests).size, 2);
      assert.property(ready, "networkInterfaces");
      const next = [(yield* Queue.take(told)).value, (yield* Queue.take(told)).value];
      const changed = next.find((value) => value?.type === "providers");
      assert.deepEqual(changed?.providers, [{ ...provider, enabled: false }]);
      assert.deepEqual(
        next.find((value) => value?.type !== "providers"),
        { version: 1, type: "environmentThemesUpdated", payload: { themes: [] } },
      );
    }).pipe(Effect.provide(layerServices));
  }).pipe(Effect.scoped),
);
