import { DEFAULT_HOSTED_APP_URL } from "@ortres/shared/connectAuth";
import * as Config from "effect/Config";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as SqlClient from "effect/sql/SqlClient";

import { AuthOwner } from "../auth/AuthOwner.ts";
import { DPOP_REPLAY_MARKER_PREFIX } from "../auth/dpop.ts";
import * as ServerSecretStore from "../auth/ServerSecretStore.ts";
import { SIGNING_SECRET_NAME } from "../auth/SessionStore.ts";
import { hostedAppUrlConfig } from "../cloud/publicConfig.ts";
import * as ServerConfig from "../config.ts";
import * as ServerEnvironment from "../environment/ServerEnvironment.ts";
import { BUILD_MIGRATION_HEAD } from "../persistence/databaseMigrationHead.ts";
import * as SecureRandom from "effect/crypto/SecureRandom";
import * as Settings from "../serverSettings.ts";
import { OrtresdAuthCalls } from "./OrtresdAuthRpcs.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";

/** Signs clients in with ortresd. Off unless the variable is set. ortresd reads it too. */
const enabled = Config.Boolean("ORTRES_RUST_AUTH").pipe(Config.withDefault(false), Effect.orDie);

const AUTH_TABLES = ["auth_sessions", "auth_pairing_links", "auth_connect_devices"] as const;

const keepSignInHere = (reason: string) =>
  Effect.logWarning(
    `ORTRES_RUST_AUTH has no effect, so this server signs clients in: ${reason}`,
  ).pipe(Effect.as("node" as const));

/** Why ortresd cannot sign in every client of this server as this server would. */
const unfit = Effect.gen(function* () {
  const { managedPolicy } = yield* Settings.ServerSettingsService;
  if (managedPolicy !== undefined) {
    return "an administrator's policy applies, which ortresd does not know yet";
  }
  const { devUrl, devAuthToken } = yield* ServerConfig.ServerConfig;
  return devUrl !== undefined || devAuthToken !== undefined
    ? "a development server has origins and a token that ortresd does not know"
    : null;
});

/** ortresd is the one writer of these tables, so this server's connection refuses each write. */
const refuseWrites = Effect.gen(function* () {
  const sql = yield* SqlClient.SqlClient;
  for (const table of AUTH_TABLES) {
    for (const write of ["INSERT", "UPDATE", "DELETE"]) {
      yield* sql.unsafe(`
        CREATE TEMP TRIGGER "ortresd_owns_${table}_${write}" BEFORE ${write} ON main."${table}"
        BEGIN SELECT RAISE(ABORT, 'ortresd owns ${table}'); END
      `);
    }
  }
});

/** Not the markers of cloud proofs, which this server still checks. */
export const leaveSecrets = (secretsDir: string) =>
  ServerSecretStore.refuseWrites(
    secretsDir,
    (name) => name === SIGNING_SECRET_NAME || name.startsWith(DPOP_REPLAY_MARKER_PREFIX),
  );

/**
 * Sign-in stays here only when ortresd says so. A lost answer ends this server, since ortresd may
 * own it by then; a server that ends before it confirms leaves nobody who writes.
 */
const askOrtresd = Effect.gen(function* () {
  const config = yield* ServerConfig.ServerConfig;
  const ortresd = yield* OrtresdAuthCalls;
  const keepReason = yield* unfit;
  const answer = yield* ortresd["internal.auth.takeOver"]({
    databasePath: config.dbPath,
    migrationHead: BUILD_MIGRATION_HEAD,
    keepReason,
  }).pipe(
    Effect.timeout("30 seconds"),
    Effect.catchCauseIf(OrtresdInternal.isDeferral, () =>
      Effect.succeed({ owner: "node" as const, reason: "ortresd handed it back" }),
    ),
    Effect.orDie,
  );
  if (answer.owner === "node") return yield* keepSignInHere(answer.reason);
  if (keepReason !== null) return yield* Effect.die("ortresd took sign-in without being asked");
  const { getEnvironmentId } = yield* ServerEnvironment.ServerEnvironmentIdentity;
  yield* refuseWrites.pipe(Effect.orDie);
  yield* leaveSecrets(config.secretsDir);
  yield* ortresd["internal.auth.begin"]({
    environmentId: yield* getEnvironmentId,
    mode: config.mode,
    host: config.host ?? null,
    port: config.port,
    stateDir: config.stateDir,
    secretsDir: config.secretsDir,
    settingsPath: config.settingsPath,
    hostedAppUrl: yield* hostedAppUrlConfig.pipe(
      Effect.orElseSucceed(() => DEFAULT_HOSTED_APP_URL),
    ),
    desktopBootstrapToken: config.desktopBootstrapToken ?? null,
    desktopBootstrapSecret: config.desktopBootstrapSecret ?? null,
  }).pipe(Effect.timeout("30 seconds"), Effect.orDie);
  yield* Effect.logInfo("ortresd signs clients in");
  return "ortresd" as const;
});

const layerIdentity = ServerEnvironment.layerIdentity.pipe(
  Layer.provide(SecureRandom.layerWebCrypto),
);

/**
 * Settles who owns sign-in, for all that is built above it. What reads or writes sign-in must
 * build after it. The two layers are built this early only with the variable set.
 */
export const layerOwner = <E, R, E2, R2>(
  layerSettings: Layer.Layer<Settings.ServerSettingsService, E, R>,
  layerOrtresd: Layer.Layer<OrtresdAuthCalls, E2, R2>,
) =>
  Layer.unwrap(
    Effect.gen(function* () {
      if (!(yield* enabled)) return Layer.empty;
      if (Option.isNone(yield* OrtresdInternal.OrtresdInternalConfig)) {
        return Layer.effectDiscard(keepSignInHere("ortresd did not start this server"));
      }
      return Layer.unwrap(Effect.map(askOrtresd, (owner) => Layer.succeed(AuthOwner, owner))).pipe(
        Layer.provide([layerOrtresd, layerSettings, layerIdentity]),
      );
    }),
  );
