import { ProviderSetupError, WsServerRefreshProvidersRpc } from "@ortres/contracts";
import * as SecretResolver from "@ortres/secret-provider-core/server/SecretResolver";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Schema from "effect/Schema";

import * as ProjectService from "../project/ProjectService.ts";
import * as ProviderInstanceRegistry from "../provider/ProviderInstanceRegistry.ts";
import * as ProviderRegistry from "../provider/ProviderRegistry.ts";
import {
  prepareProviderRefresh,
  type ProviderRefreshServices,
  runProviderRefresh,
} from "../provider/providerRefresh.ts";
import * as Settings from "../serverSettings.ts";
import * as OrtresdProviderList from "./OrtresdProviderList.ts";

type Services = ProviderRefreshServices<unknown>;

/**
 * Projects and secrets are built above `layerVcs`, where ortresd's requests are served. `layerVcs`
 * provides this service empty and `layerRegister`, next to the runtime, fills it.
 */
export class OrtresdProviderRefresh extends Context.Service<
  OrtresdProviderRefresh,
  {
    readonly register: (services: Services) => Effect.Effect<void>;
    /** Dies while nothing is registered. */
    readonly services: Effect.Effect<Services>;
  }
>()("ortres/ortresd/OrtresdProviderRefresh") {}

export const layer = Layer.sync(OrtresdProviderRefresh, () => {
  let registered: Services | null = null;
  return {
    register: Effect.fn("OrtresdProviderRefresh.register")(function* (services: Services) {
      yield* Effect.sync(() => {
        registered = services;
      });
    }),
    services: Effect.suspend(() =>
      registered === null
        ? Effect.die("No provider registry is registered yet")
        : Effect.succeed(registered),
    ),
  };
});

export const layerRegister = Layer.effectDiscard(
  Effect.gen(function* () {
    const refresh = yield* OrtresdProviderRefresh;
    const projects = yield* ProjectService.ProjectService;
    yield* refresh.register({
      registry: yield* ProviderRegistry.ProviderRegistry,
      instances: yield* ProviderInstanceRegistry.ProviderInstanceRegistry,
      secrets: yield* SecretResolver.SecretResolver,
      settings: (yield* Settings.ServerSettingsService).getSettings,
      workspaceScanDirectory: projects.workspaceScanDirectory,
    });
  }),
);

const decodeInput = Schema.decodeUnknownEffect(WsServerRefreshProvidersRpc.payloadSchema);
const encodeSetupError = Schema.encodeEffect(Schema.toCodecJson(ProviderSetupError));

/**
 * The registry's part of `server.refreshProviders`. ortresd reads the usage limits between the two
 * and words the answer (server_refresh_providers.rs).
 */
export const makeHandlers = Effect.gen(function* () {
  const refresh = yield* OrtresdProviderRefresh;
  const providerList = yield* OrtresdProviderList.make;
  return {
    providerRefreshPrepare: Effect.fn("OrtresdProviderRefresh.prepare")(function* (
      payload: unknown,
    ) {
      const input = yield* decodeInput(payload).pipe(Effect.orDie);
      yield* prepareProviderRefresh(yield* refresh.services, input);
      return null;
    }),
    providerRefreshRun: Effect.fn("OrtresdProviderRefresh.run")(function* (payload: unknown) {
      const input = yield* decodeInput(payload).pipe(Effect.orDie);
      const services = yield* refresh.services;
      return yield* runProviderRefresh(services, input).pipe(
        Effect.flatMap((providers): Effect.Effect<unknown> => {
          const oneCwd = input.instanceId !== undefined && input.cwd !== undefined;
          if (input.omitProviders === true && !oneCwd) return Effect.succeed({ providers: [] });
          return providerList(providers, {
            workspaceSnapshots: input.workspaceSnapshotsOnDemand !== true || oneCwd,
            catalogs: oneCwd && input.providerCatalogsOnDemand === true,
          });
        }),
        Effect.catch((error) =>
          encodeSetupError(error).pipe(
            Effect.orDie,
            Effect.map((failed): unknown => ({ failed })),
          ),
        ),
      );
    }),
  };
});
