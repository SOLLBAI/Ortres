import * as NodeOS from "node:os";

import { ServerConfigStreamEvent } from "@ortres/contracts";
import * as Effect from "effect/Effect";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";

import * as EnvironmentTheme from "../environmentTheme.ts";
import * as Keybindings from "../keybindings.ts";
import * as EventLoopMonitor from "../observability/EventLoopMonitor.ts";
import * as ProviderRegistry from "../provider/ProviderRegistry.ts";
import * as Settings from "../serverSettings.ts";
import * as OrtresdProviderList from "./OrtresdProviderList.ts";

export const Feed = Schema.Struct({
  topic: Schema.Literal("serverConfig"),
  workspaceSnapshots: Schema.Boolean,
  catalogs: Schema.Boolean,
  environmentThemes: Schema.Boolean,
  client: Schema.Struct({
    secretReferences: Schema.Boolean,
    httpUsageLimitSources: Schema.Boolean,
  }),
});

const encodeEvent = Schema.encodeEffect(Schema.toCodecJson(ServerConfigStreamEvent));

/**
 * What `subscribeServerConfig` needs of this server while ortresd answers it
 * (server_config_stream.rs): first the providers and what only this process knows, then each
 * change of the providers, and the events of the rest as the client gets them.
 */
export const make = Effect.gen(function* () {
  const keybindings = yield* Keybindings.Keybindings;
  const settings = yield* Settings.ServerSettingsService;
  const providers = yield* ProviderRegistry.ProviderRegistry;
  const themes = yield* EnvironmentTheme.EnvironmentThemeService;
  const eventLoop = yield* EventLoopMonitor.EventLoopMonitor;
  const providerList = yield* OrtresdProviderList.make;

  return (feed: typeof Feed.Type): Stream.Stream<unknown> =>
    Stream.unwrap(
      Effect.gen(function* () {
        // Subscribed before anything is read, so no change after `ready` is missed.
        const keybindingsChanges = yield* keybindings.subscribeChanges;
        const settingsChanges = yield* settings.subscribeChanges;
        const first = yield* providerList(yield* providers.getProviders, feed);
        const lastEventLoopStall = yield* eventLoop.latestNoticeableStall;
        const ready: unknown = {
          type: "ready",
          ...first,
          networkInterfaces: NodeOS.networkInterfaces(),
          ...(lastEventLoopStall === undefined ? {} : { lastEventLoopStall }),
        };
        const providerChanges = Stream.concat(
          Stream.succeed(first),
          Stream.concat(Stream.fromEffect(providers.getProviders), providers.streamChanges).pipe(
            Stream.mapEffect((current) => providerList(current, feed)),
          ),
        ).pipe(
          Stream.changesWith(
            (previous, next) => JSON.stringify(previous) === JSON.stringify(next),
          ),
          Stream.drop(1),
          Stream.map((list) => ({ type: "providers", ...list })),
        );
        const events: Stream.Stream<ServerConfigStreamEvent> = Stream.merge(
          keybindingsChanges.pipe(
            Stream.map(({ keybindings, issues }) => ({
              version: 1 as const,
              type: "keybindingsUpdated" as const,
              payload: { keybindings, issues },
            })),
          ),
          Stream.merge(
            settingsChanges.pipe(
              Stream.map((current) => ({
                version: 1 as const,
                type: "settingsUpdated" as const,
                payload: { settings: Settings.redactServerSettingsForClient(current, feed.client) },
              })),
            ),
            feed.environmentThemes
              ? themes.streamChanges.pipe(
                  Stream.map((current) => ({
                    version: 1 as const,
                    type: "environmentThemesUpdated" as const,
                    payload: { themes: current },
                  })),
                )
              : Stream.empty,
          ),
        );
        return Stream.concat(
          Stream.succeed(ready),
          Stream.merge(
            providerChanges,
            events.pipe(Stream.mapEffect((event) => encodeEvent(event).pipe(Effect.orDie))),
          ),
        );
      }),
    );
});
