import { DesktopUpdateStatusReport, PullRequestRef, ServerSettings } from "@ortres/contracts";
import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";

import { GitManager } from "../git/GitManager.ts";
import * as PullRequestService from "../pullRequest/PullRequestService.ts";
import * as DesktopHostChannel from "../resourceMonitor/DesktopHostChannel.ts";
import * as Settings from "../serverSettings.ts";
import { VcsStatusBroadcaster } from "../vcs/VcsStatusBroadcaster.ts";
import * as OrtresdAuthAccessFeed from "./OrtresdAuthAccessFeed.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";
import * as OrtresdServerConfig from "./OrtresdServerConfig.ts";

const Feed = Schema.Union([
  Schema.Struct({
    topic: Schema.Literals([
      "settings",
      "merges",
      "pullRequestStates",
      "gitPullRequestStates",
      "branches",
      "authAccess",
      "desktopUpdates",
    ]),
  }),
  Schema.Struct({ topic: Schema.Literal("pullRequestChanges"), reference: PullRequestRef }),
  Schema.Struct({
    topic: Schema.Literal("serverConfig"),
    options: Schema.Struct({
      usageLimitsCommand: Schema.Boolean,
      workspaceSnapshotsOnDemand: Schema.Boolean,
      providerCatalogsOnDemand: Schema.Boolean,
      providerCatalogDigests: Schema.Boolean,
    }),
  }),
]);
const encodeDesktopUpdate = Schema.encodeEffect(DesktopUpdateStatusReport);
const decodeFollow = Schema.decodeUnknownEffect(Schema.Struct({ id: Schema.String, feed: Feed }));
const decodeUnfollow = Schema.decodeUnknownEffect(Schema.Struct({ id: Schema.String }));
const encodeSettings = Schema.encodeEffect(ServerSettings);

/**
 * The changes that only this server sees and ortresd's background services wait for. ortresd names
 * each feed it follows by an id and asks again while it does, so a feed outlives a restart of this
 * server (host_events.rs).
 */
export const makeHandlers = Effect.gen(function* () {
  const ortresd = yield* OrtresdInternal.OrtresdThreadCalls;
  const settings = yield* Settings.ServerSettingsService;
  const pullRequests = yield* PullRequestService.PullRequestService;
  const git = yield* GitManager;
  const vcsStatus = yield* VcsStatusBroadcaster;
  const desktop = yield* DesktopHostChannel.DesktopHostChannel;
  const authAccess = yield* OrtresdAuthAccessFeed.make;
  const serverConfig = yield* OrtresdServerConfig.make;
  const scope = yield* Effect.scope;
  const followed = new Map<string, Fiber.Fiber<boolean>>();

  const streamOf = (feed: typeof Feed.Type): Stream.Stream<unknown> => {
    switch (feed.topic) {
      case "settings":
        return settings.streamChanges.pipe(
          Stream.mapEffect((current) =>
            encodeSettings(
              Settings.redactServerSettingsForClient(current, {
                secretReferences: true,
                httpUsageLimitSources: true,
              }),
            ).pipe(Effect.orDie),
          ),
        );
      case "merges":
        return Stream.unwrap(pullRequests.subscribeMerges);
      case "pullRequestStates":
        return Stream.unwrap(pullRequests.subscribeStateChanges);
      case "gitPullRequestStates":
        return Stream.unwrap(git.subscribePullRequestStateChanges);
      case "branches":
        return vcsStatus.streamBranchChanges;
      case "authAccess":
        return authAccess;
      // The first value tells ortresd that no later report is missed.
      case "desktopUpdates":
        return Stream.unwrap(
          Effect.map(desktop.desktopUpdates, ({ latest, changes }) =>
            Stream.concat(Stream.succeed(Option.getOrNull(latest)), changes),
          ),
        ).pipe(
          Stream.mapEffect((report) =>
            report === null ? Effect.succeed(null) : encodeDesktopUpdate(report).pipe(Effect.orDie),
          ),
        );
      case "serverConfig":
        return serverConfig.feed(feed.options);
      case "pullRequestChanges":
        return pullRequests.changes(feed.reference).pipe(Stream.map(() => null));
    }
  };
  /** Whether ortresd still follows. It says no after a restart, which gave its feeds new ids. */
  const tell = (id: string, value: unknown, ended: boolean) =>
    ortresd["internal.orchestration.hostEvent"]({ id, value, ended }).pipe(
      Effect.catchCause((cause) =>
        Effect.logWarning("ortresd did not take a change it follows", { cause }).pipe(
          Effect.as(true),
        ),
      ),
    );

  return {
    orchestrationFollow: Effect.fn("OrtresdHostFeeds.follow")(function* (payload: unknown) {
      const { id, feed } = yield* decodeFollow(payload).pipe(Effect.orDie);
      if (followed.has(id)) return null;
      const fiber = yield* streamOf(feed).pipe(
        Stream.mapEffect((value) => tell(id, value, false)),
        Stream.takeWhile((follows) => follows),
        Stream.runDrain,
        Effect.andThen(Effect.suspend(() => tell(id, null, true))),
        Effect.ensuring(Effect.sync(() => followed.delete(id))),
        Effect.forkIn(scope),
      );
      followed.set(id, fiber);
      return null;
    }),
    orchestrationUnfollow: Effect.fn("OrtresdHostFeeds.unfollow")(function* (payload: unknown) {
      const { id } = yield* decodeUnfollow(payload).pipe(Effect.orDie);
      const fiber = followed.get(id);
      if (fiber !== undefined) yield* Fiber.interrupt(fiber);
      return null;
    }),
  };
});
