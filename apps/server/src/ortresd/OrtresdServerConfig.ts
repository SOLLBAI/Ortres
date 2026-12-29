import * as NodeOS from "node:os";

import { ServerProviders } from "@ortres/contracts";
import * as HostProcess from "@ortres/shared/HostProcess";
import * as Effect from "effect/Effect";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";

import packageJson from "../../package.json" with { type: "json" };
import * as ServerConfig from "../config.ts";
import * as EventLoopMonitor from "../observability/EventLoopMonitor.ts";
import * as ProviderInstanceRegistry from "../provider/ProviderInstanceRegistry.ts";
import * as ProviderRegistry from "../provider/ProviderRegistry.ts";
import {
  type ProviderSnapshotOptions,
  providerSnapshotsForClient,
} from "../provider/providerSnapshotsForClient.ts";
import * as UsageLimitSources from "../usage/UsageLimitSources.ts";

const encodeProviders = Schema.encodeEffect(Schema.toCodecJson(ServerProviders));

/** What ortresd needs of this process and its options to describe this server as it would itself. */
export const serverFacts = Effect.gen(function* () {
  const config = yield* ServerConfig.ServerConfig;
  return {
    mode: config.mode,
    development: config.devUrl !== undefined,
    tailscaleServeEnabled: config.tailscaleServeEnabled,
    tailscaleServePort: config.tailscaleServePort,
    desktopAppUpdate: config.desktopAppUpdate === true && config.desktopHostControlFd !== undefined,
    version: packageJson.version,
    architecture: yield* HostProcess.Architecture,
    process: {
      executablePath: yield* HostProcess.ExecutablePath,
      arguments: (yield* HostProcess.Arguments).slice(0, 2),
      isExecutable: yield* HostProcess.IsExecutable,
      invokedAs: yield* HostProcess.InvokedAs,
      workingDirectory: yield* HostProcess.WorkingDirectory,
      homeDirectory: yield* HostProcess.HomeDirectory,
    },
  };
});

/**
 * The parts of the server config that only this process knows, while ortresd answers
 * `server.getConfig` and `subscribeServerConfig` (server_get_config.rs): the providers it runs, its
 * event loop, and the interfaces as `os.networkInterfaces` orders them.
 */
export const make = Effect.gen(function* () {
  const providerRegistry = yield* ProviderRegistry.ProviderRegistry;
  const providerInstances = yield* ProviderInstanceRegistry.ProviderInstanceRegistry;
  const usageLimitSources = yield* UsageLimitSources.UsageLimitSources;
  const eventLoop = yield* EventLoopMonitor.EventLoopMonitor;

  const facts = Effect.fn("OrtresdServerConfig.facts")(function* (providers: ServerProviders) {
    const lastEventLoopStall = yield* eventLoop.latestNoticeableStall;
    return {
      providers: yield* encodeProviders(providers).pipe(Effect.orDie),
      networkInterfaces: NodeOS.networkInterfaces(),
      ...(lastEventLoopStall === undefined ? {} : { lastEventLoopStall }),
    };
  });

  return {
    handlers: {
      serverConfigFacts: (_payload: unknown) =>
        providerRegistry.getProviders.pipe(Effect.flatMap(facts)),
    },
    /** For one config subscriber: first the facts as they are now, then each change of providers. */
    feed: (options: ProviderSnapshotOptions) =>
      providerSnapshotsForClient(
        { providerRegistry, providerInstances, usageLimitSources },
        options,
      ).pipe(
        Stream.zipWithIndex,
        Stream.mapEffect(([providers, index]) =>
          index === 0
            ? facts(providers)
            : encodeProviders(providers).pipe(
                Effect.orDie,
                Effect.map((encoded) => ({ providers: encoded })),
              ),
        ),
      ),
  };
});
