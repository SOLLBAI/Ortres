import {
  providerInstanceConfigEnabledFlag,
  resolveProviderInstanceEnabled,
  ServerSettings,
} from "@ortres/contracts";
import { isCommandAvailable } from "@ortres/shared/shell";
import * as Config from "effect/Config";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as Schema from "effect/Schema";
import * as SqlClient from "effect/sql/SqlClient";

import * as ServerConfig from "../config.ts";
import { countPendingThreads } from "../orchestration-v2/legacy/LegacyV1ThreadImporter.ts";
import { ThreadsOwner } from "../orchestration-v2/ThreadsOwner.ts";
import { BUILD_MIGRATION_HEAD } from "../persistence/databaseMigrationHead.ts";
import { deriveProviderInstanceConfigMap } from "../provider/ProviderInstanceRegistryHydration.ts";
import * as Settings from "../serverSettings.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";
import { isRunnable } from "./OrtresdProviderInstances.ts";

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

/** An `ortresd --without-node` copies the home before it takes one over that Node has used since. */
const HOME_OWNER_FILE = "server-owner-kind.json";
const forgetHomeOwner = Effect.gen(function* () {
  const { dbPath } = yield* ServerConfig.ServerConfig;
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  yield* fs.remove(path.join(path.dirname(dbPath), HOME_OWNER_FILE), { force: true });
}).pipe(
  Effect.catch((cause) =>
    Effect.logWarning(
      "Could not record that Node uses this home, so a later server without Node may not copy it first",
      { cause },
    ),
  ),
);

const keepThreadsHere = (reason: string) =>
  Effect.logWarning(
    `ORTRES_RUST_ORCHESTRATOR has no effect, so this server runs the threads: ${reason}`,
  ).pipe(Effect.andThen(forgetCurrentBackup), Effect.as("node" as const));

/**
 * Why ortresd cannot run every thread of this server, or undefined. Asked before it takes the
 * tables: afterwards such a thread could only fail at its next message.
 */
const unfit = Effect.gen(function* () {
  const service = yield* Settings.ServerSettingsService;
  if (service.managedPolicy !== undefined) {
    return "an administrator's policy applies, which ortresd does not know yet";
  }
  if (!(yield* isCommandAvailable("git"))) return "ortresd needs Git to run threads";
  const settings = yield* service.getSettings;
  const runnable = new Set<string>();
  for (const [id, instance] of Object.entries(deriveProviderInstanceConfigMap(settings))) {
    if (isRunnable(instance.driver)) {
      if (!resolveProviderInstanceEnabled(instance)) continue;
      runnable.add(id);
      continue;
    }
    // One without an on/off choice is turned on at startup when its CLI is found.
    const undecided =
      id in settings.providerInstances &&
      instance.enabled === undefined &&
      providerInstanceConfigEnabledFlag(instance.config) === undefined;
    if (undecided || resolveProviderInstanceEnabled(instance)) {
      return `the provider ${id} is on, and ortresd cannot run its agent yet`;
    }
  }
  // Imported first, so that the check below sees the providers of all threads.
  if ((yield* countPendingThreads) > 0) {
    return "threads of an older version are still to be imported";
  }
  const sql = yield* SqlClient.SqlClient;
  const used = yield* sql<{ readonly instanceId: string | null }>`
    SELECT DISTINCT provider_instance_id AS "instanceId"
    FROM orchestration_v2_projection_threads WHERE deleted_at IS NULL
  `;
  const missing = used.find(({ instanceId }) => instanceId === null || !runnable.has(instanceId));
  return missing === undefined
    ? undefined
    : `a thread uses the provider ${missing.instanceId ?? "(none)"}, which is off or whose agent ortresd cannot run yet`;
}).pipe(
  Effect.catch((cause) =>
    Effect.logWarning("Could not check whether ortresd can run the threads", { cause }).pipe(
      Effect.as("the providers of the threads could not be read"),
    ),
  ),
);

/**
 * ortresd is the one writer of these tables. A write that this server still tried would leave them
 * in a state that ortresd does not know, so its connection refuses each one.
 */
const refuseWrites = Effect.gen(function* () {
  const sql = yield* SqlClient.SqlClient;
  const tables = yield* sql<{ readonly name: string }>`
    SELECT name FROM sqlite_schema
    WHERE type = 'table'
      AND (name GLOB 'orchestration_*' OR name = 'projection_projects')
      AND name NOT GLOB 'orchestration_v2_message_search*'
  `;
  for (const { name } of tables) {
    for (const write of ["INSERT", "UPDATE", "DELETE"]) {
      yield* sql.unsafe(`
        CREATE TEMP TRIGGER "ortresd_owns_${name}_${write}" BEFORE ${write} ON main."${name}"
        BEGIN SELECT RAISE(ABORT, 'ortresd owns ${name}'); END
      `);
    }
  }
});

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
  const reason = yield* unfit;
  if (reason !== undefined) return yield* keepThreadsHere(reason);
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
  yield* refuseWrites.pipe(Effect.orDie);
  yield* Effect.logInfo("ortresd runs the threads", { backup: answer.backup });
  return "ortresd" as const;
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

/**
 * Settles who owns the threads, for all that is built above it. What uses the database must build
 * after it. `layerSettings` is built this early only with the variable set.
 */
export const layerOwner = <E, R>(
  layerSettings: Layer.Layer<Settings.ServerSettingsService, E, R>,
) =>
  Layer.unwrap(
    Effect.gen(function* () {
      yield* forgetHomeOwner;
      if (!(yield* enabled)) return Layer.effectDiscard(forgetCurrentBackup);
      if (Option.isNone(yield* OrtresdInternal.OrtresdInternalConfig)) {
        return Layer.effectDiscard(keepThreadsHere("ortresd did not start this server"));
      }
      return Layer.unwrap(
        Effect.map(askOrtresd, (owner) => Layer.succeed(ThreadsOwner, owner)),
      ).pipe(Layer.provide([OrtresdInternal.layerFromConfig, layerSettings]));
    }),
  );
