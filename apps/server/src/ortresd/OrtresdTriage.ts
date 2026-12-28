import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";

import packageJson from "../../package.json" with { type: "json" };
import * as ServerConfig from "../config.ts";
import * as TriageService from "../triage/TriageService.ts";

/**
 * ortresd answers `server.prepareTriage` when it started this server. The session's context file
 * describes this process, where the agents run, so ortresd asks for it.
 */

interface TriageHost {
  readonly baseDir: string;
  readonly stateDir: string;
  readonly dbPath: string;
  readonly settingsPath: string;
  readonly logsDir: string;
  readonly providerEventLogPath: string;
  readonly terminalLogsDir: string;
  readonly providerStatusCacheDir: string;
  readonly secretsDir: string;
  readonly serverVersion: string;
  readonly nodeVersion: string;
  readonly pid: number;
}

const Registered = Context.Reference<{ host: TriageHost | null }>(
  "ortres/ortresd/OrtresdTriage/Registered",
  { defaultValue: () => ({ host: null }) },
);

export const makeHandlers = Effect.gen(function* () {
  const registered = yield* Registered;
  return {
    triageHost: () =>
      Effect.suspend(() =>
        registered.host === null
          ? Effect.die("Triage is not ready yet")
          : Effect.succeed(registered.host),
      ),
  };
});

/**
 * Needs `TriageService`: building it removes the clones an earlier process left half done, which
 * must not hit one that ortresd just started.
 */
export const layerRegister = Layer.effectDiscard(
  Effect.gen(function* () {
    yield* TriageService.TriageService;
    const config = yield* ServerConfig.ServerConfig;
    const registered = yield* Registered;
    registered.host = {
      baseDir: config.baseDir,
      stateDir: config.stateDir,
      dbPath: config.dbPath,
      settingsPath: config.settingsPath,
      logsDir: config.logsDir,
      providerEventLogPath: config.providerEventLogPath,
      terminalLogsDir: config.terminalLogsDir,
      providerStatusCacheDir: config.providerStatusCacheDir,
      secretsDir: config.secretsDir,
      serverVersion: packageJson.version,
      nodeVersion: process.version,
      pid: process.pid,
    };
  }),
);
