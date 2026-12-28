import * as HostProcess from "@ortres/shared/HostProcess";
import * as Effect from "effect/Effect";
import * as ChildProcessSpawner from "effect/process/ChildProcessSpawner";

import { readRepairedEnvironment, refreshPathFromLoginShell } from "../os-jank.ts";
import * as SourceControlProviderRegistry from "../sourceControl/SourceControlProviderRegistry.ts";

/**
 * What ortresd asks when it answers `server.discoverSourceControl`. This server repairs `PATH` for
 * both, and it caches which forge claims a remote, as ortresd does.
 */
export const makeHandlers = Effect.gen(function* () {
  const registry = yield* SourceControlProviderRegistry.SourceControlProviderRegistry;
  const spawner = yield* ChildProcessSpawner.ChildProcessSpawner;
  const environment = yield* HostProcess.Environment;
  return {
    sourceControlRefreshPath: () =>
      refreshPathFromLoginShell().pipe(
        Effect.provideService(ChildProcessSpawner.ChildProcessSpawner, spawner),
        Effect.map(() => readRepairedEnvironment(environment)),
      ),
    sourceControlRescanned: () => Effect.as(registry.forgetUnknownRemotes, null),
  };
});
