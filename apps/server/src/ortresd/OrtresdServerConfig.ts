import * as NodeOS from "node:os";

import { ServerProviders } from "@ortres/contracts";
import * as HostProcess from "@ortres/shared/HostProcess";
import * as Effect from "effect/Effect";
import * as Schema from "effect/Schema";

import packageJson from "../../package.json" with { type: "json" };
import * as ServerConfig from "../config.ts";
import * as EventLoopMonitor from "../observability/EventLoopMonitor.ts";
import * as ProviderRegistry from "../provider/ProviderRegistry.ts";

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
 * The parts of `server.getConfig` that only this process knows, while ortresd answers it
 * (server_get_config.rs): the providers it runs, its event loop, and the interfaces as
 * `os.networkInterfaces` orders them.
 */
export const makeHandlers = Effect.gen(function* () {
  const providers = yield* ProviderRegistry.ProviderRegistry;
  const eventLoop = yield* EventLoopMonitor.EventLoopMonitor;
  return {
    serverConfigFacts: Effect.fn("serverConfigFacts")(function* (_payload: unknown) {
      const lastEventLoopStall = yield* eventLoop.latestNoticeableStall;
      return {
        providers: yield* encodeProviders(yield* providers.getProviders).pipe(Effect.orDie),
        networkInterfaces: NodeOS.networkInterfaces(),
        ...(lastEventLoopStall === undefined ? {} : { lastEventLoopStall }),
      };
    }),
  };
});
