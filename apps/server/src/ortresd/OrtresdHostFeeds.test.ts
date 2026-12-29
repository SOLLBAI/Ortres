import { assert, it } from "@effect/vitest";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Queue from "effect/Queue";
import * as Stream from "effect/Stream";

import * as PairingGrantStore from "../auth/PairingGrantStore.ts";
import * as SessionStore from "../auth/SessionStore.ts";
import { GitManager } from "../git/GitManager.ts";
import * as PullRequestService from "../pullRequest/PullRequestService.ts";
import * as DesktopHostChannel from "../resourceMonitor/DesktopHostChannel.ts";
import * as Settings from "../serverSettings.ts";
import { VcsStatusBroadcaster } from "../vcs/VcsStatusBroadcaster.ts";
import * as ProviderInstanceRegistry from "../provider/ProviderInstanceRegistry.ts";
import * as ProviderRegistry from "../provider/ProviderRegistry.ts";
import * as UsageLimitSources from "../usage/UsageLimitSources.ts";
import * as OrtresdHostFeeds from "./OrtresdHostFeeds.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";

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
      Layer.mock(VcsStatusBroadcaster)({
        streamBranchChanges: Stream.make(
          { cwd: "/one", refName: "main" },
          { cwd: "/two", refName: null },
        ),
      }),
      Settings.layerTest(),
      Layer.mock(PairingGrantStore.PairingGrantStore)({}),
      DesktopHostChannel.layerTest(),
      Layer.mock(ProviderInstanceRegistry.ProviderInstanceRegistry)({}),
      Layer.mock(ProviderRegistry.ProviderRegistry)({}),
      Layer.mock(UsageLimitSources.UsageLimitSources)({}),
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
