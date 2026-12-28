import { DatabaseReclaimError } from "@ortres/contracts";
import * as Context from "effect/Context";
import * as Deferred from "effect/Deferred";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Stream from "effect/Stream";
import * as RpcClientError from "effect/rpc/RpcClientError";
import * as Schema from "effect/Schema";

import { resolveHostCliCommand } from "../cli/invocation.ts";
import * as ServerConfig from "../config.ts";
import * as DatabaseStorage from "../persistence/DatabaseStorage.ts";
import { forkParked } from "../serverActivation.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";

/**
 * When ortresd started this server it runs the database's maintenance: compaction, returning free
 * pages, and the accounting Settings shows. This server only stops itself when ortresd asks, and
 * repairs the file on its next start (cli/server.ts), before either process opens it.
 */

/** How this server restarts, filled once `ServerRestart` is known. */
const Restart = Context.Reference<{ restart: Effect.Effect<void> | null }>(
  "ortres/ortresd/OrtresdDatabaseStorage/Restart",
  { defaultValue: () => ({ restart: null }) },
);

export const makeHandlers = Effect.gen(function* () {
  const registered = yield* Restart;
  return {
    databaseStorageRestart: () =>
      Effect.suspend(() =>
        registered.restart === null
          ? Effect.die("This server cannot restart itself")
          : Effect.as(registered.restart, null),
      ),
  };
});

const ACTIVATE_RETRY = Duration.seconds(2);
const isUnanswered = Schema.is(RpcClientError.RpcClientError);

/**
 * Asks ortresd to take over. Only its deferral lets this server run the maintenance itself, so
 * anything else is asked again.
 */
const activate = Effect.fn("OrtresdDatabaseStorage.activate")(function* (canRestart: boolean) {
  const ortresd = yield* OrtresdInternal.OrtresdInternal;
  const { baseDir, dbPath } = yield* ServerConfig.ServerConfig;
  const { command: compactCommand } = yield* resolveHostCliCommand("doctor", [
    "--base-dir",
    baseDir,
  ]);
  const input = { baseDir, dbPath, compactCommand, canRestart };
  while (true) {
    const exit = yield* Effect.exit(ortresd["internal.databaseStorage.activate"](input));
    if (exit._tag === "Success") return true;
    if (OrtresdInternal.isDeferral(exit.cause)) return false;
    yield* Effect.logWarning("Could not hand the database maintenance to ortresd", {
      cause: exit.cause,
    });
    yield* Effect.sleep(ACTIVATE_RETRY);
  }
});

/** `DatabaseStorage` of whoever maintains the database. */
export const layerOrtresd = Layer.effect(
  DatabaseStorage.DatabaseStorage,
  Effect.gen(function* () {
    const ortresd = yield* OrtresdInternal.OrtresdInternal;
    const restart = yield* DatabaseStorage.ServerRestart;
    const registered = yield* Restart;
    registered.restart = restart;
    const owner = yield* Deferred.make<DatabaseStorage.DatabaseStorage["Service"]>();

    const there = DatabaseStorage.DatabaseStorage.of({
      // ortresd reclaims on its own schedule.
      reclaim: Effect.void,
      status: ortresd["internal.databaseStorage.status"]().pipe(Stream.orDie),
      requestReclaim: ortresd["internal.databaseStorage.requestReclaim"]().pipe(
        Effect.asVoid,
        Effect.mapError((error) =>
          isUnanswered(error)
            ? new DatabaseReclaimError({ reason: "Could not prepare the repair. Try again." })
            : error,
        ),
      ),
    });
    yield* forkParked(
      activate(restart !== null).pipe(
        Effect.flatMap((owns) => (owns ? Effect.succeed(there) : DatabaseStorage.make)),
        Effect.flatMap((storage) => Deferred.succeed(owner, storage)),
      ),
    );

    return DatabaseStorage.DatabaseStorage.of({
      reclaim: Effect.flatMap(Deferred.await(owner), (storage) => storage.reclaim),
      status: Stream.unwrap(
        Effect.gen(function* () {
          const status = Stream.unwrap(
            Effect.map(Deferred.await(owner), (storage) => storage.status),
          );
          if (yield* Deferred.isDone(owner)) return status;
          return Stream.concat(Stream.succeed(null), status);
        }),
      ),
      requestReclaim: Effect.flatMap(Deferred.await(owner), (storage) => storage.requestReclaim),
    });
  }),
);

/** `DatabaseStorage`, run by ortresd when it started this server. */
export const layerDatabaseStorage = Layer.unwrap(
  Effect.map(
    OrtresdInternal.OrtresdInternalConfig,
    Option.match({
      onNone: () => DatabaseStorage.layer,
      onSome: () => layerOrtresd.pipe(Layer.provide(OrtresdInternal.layerFromConfig)),
    }),
  ),
);
