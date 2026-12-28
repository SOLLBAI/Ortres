import { ServerSettings } from "@ortres/contracts";
import * as Config from "effect/Config";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as Schema from "effect/Schema";

import * as ServerConfig from "../config.ts";
import { BUILD_MIGRATION_HEAD } from "../persistence/databaseMigrationHead.ts";
import * as Settings from "../serverSettings.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";

/** Runs the threads in ortresd. Off unless the variable is set. */
const enabled = Config.Boolean("ORTRES_RUST_ORCHESTRATOR").pipe(
  Config.withDefault(false),
  Effect.orDie,
);

/** ortresd's `BACKUP_FOLDER` and `CURRENT_FILE` (takeover.rs). */
const ORCHESTRATION_BACKUP_FOLDER = "orchestration-backups";
const CURRENT_BACKUP_FILE = "current.json";

/**
 * This server is about to write threads itself, so ortresd's backup no longer holds the state it
 * would take over next. The backup stays; only the record that it is current goes.
 */
const forgetCurrentBackup = Effect.gen(function* () {
  const { dbPath } = yield* ServerConfig.ServerConfig;
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  yield* fs.remove(
    path.join(path.dirname(dbPath), ORCHESTRATION_BACKUP_FOLDER, CURRENT_BACKUP_FILE),
    { force: true },
  );
}).pipe(
  Effect.catch((cause) =>
    Effect.logWarning(
      "Could not discard the record of ortresd's database backup, so ortresd may not make a new one",
      { cause },
    ),
  ),
);

const keepThreadsHere = (reason: string) =>
  Effect.logWarning(
    `ORTRES_RUST_ORCHESTRATOR has no effect, so this server runs the threads: ${reason}`,
  ).pipe(Effect.andThen(forgetCurrentBackup));

/**
 * The threads stay here only when ortresd says so or was never asked. A lost answer ends this
 * server, since ortresd may own them by then. The copy ortresd makes first can take minutes, so
 * there is no time limit.
 */
const askOrtresd = Effect.gen(function* () {
  const { dbPath } = yield* ServerConfig.ServerConfig;
  const ortresd = yield* OrtresdInternal.OrtresdInternal;
  const reached = yield* ortresd["internal.ping"]().pipe(
    Effect.timeout("10 seconds"),
    Effect.option,
  );
  if (Option.isNone(reached)) return yield* keepThreadsHere("ortresd did not answer");
  const answer = yield* ortresd["internal.orchestration.takeOver"]({
    databasePath: dbPath,
    migrationHead: BUILD_MIGRATION_HEAD,
  }).pipe(
    Effect.catchCauseIf(OrtresdInternal.isDeferral, () =>
      Effect.succeed({ owner: "node" as const, reason: "ortresd handed them back" }),
    ),
    Effect.orDie,
  );
  if (answer.owner === "node") return yield* keepThreadsHere(answer.reason);
  // Never with this ortresd (takeover_rpc.rs): this server cannot run without an orchestrator yet.
  return yield* Effect.die("ortresd took over the threads, which this server cannot leave to it");
});

const encodeSettings = Schema.encodeEffect(ServerSettings);

/** What ortresd's orchestrator asks of this server while it runs the threads. */
export const makeHandlers = Effect.gen(function* () {
  const settings = yield* Settings.ServerSettingsService;
  return {
    // Its orchestrator reads most of the settings, but no secret (node_settings.rs).
    orchestrationSettings: () =>
      settings.getSettings.pipe(
        Effect.map((current) =>
          Settings.redactServerSettingsForClient(current, {
            secretReferences: true,
            httpUsageLimitSources: true,
          }),
        ),
        Effect.flatMap(encodeSettings),
        Effect.orDie,
      ),
  };
});

/** Settles who owns the threads. What uses the database must build after it. */
export const layerOwner = Layer.unwrap(
  Effect.gen(function* () {
    if (!(yield* enabled)) return Layer.effectDiscard(forgetCurrentBackup);
    if (Option.isNone(yield* OrtresdInternal.OrtresdInternalConfig)) {
      return Layer.effectDiscard(keepThreadsHere("ortresd did not start this server"));
    }
    return Layer.effectDiscard(askOrtresd).pipe(Layer.provide(OrtresdInternal.layerFromConfig));
  }),
);
