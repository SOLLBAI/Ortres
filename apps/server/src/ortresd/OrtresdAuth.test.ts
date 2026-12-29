import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, describe, it } from "@effect/vitest";
import * as Cause from "effect/Cause";
import * as ConfigProvider from "effect/ConfigProvider";
import * as Context from "effect/Context";
import * as SecureRandom from "effect/crypto/SecureRandom";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Layer from "effect/Layer";
import * as Logger from "effect/Logger";
import * as SqlClient from "effect/sql/SqlClient";

import { AuthOwner, layerByOwner } from "../auth/AuthOwner.ts";
import * as ServerSecretStore from "../auth/ServerSecretStore.ts";
import * as ServerConfig from "../config.ts";
import { BUILD_MIGRATION_HEAD } from "../persistence/databaseMigrationHead.ts";
import * as SqlitePersistence from "../persistence/Sqlite.ts";
import * as ServerSettings from "../serverSettings.ts";
import * as OrtresdAuth from "./OrtresdAuth.ts";
import { OrtresdAuthCalls } from "./OrtresdAuthRpcs.ts";

type Answer = { readonly owner: "node"; readonly reason: string } | { readonly owner: "ortresd" };

const ORTRESD_ENV = { ORTRES_ORTRESD_URL: "ws://127.0.0.1:1", ORTRES_SIDECAR_SECRET: "secret" };
const ASKED = { ...ORTRESD_ENV, ORTRES_RUST_AUTH: "1" };

/** Whether this server's connection may still write the auth tables. */
const canWrite = (sql: SqlClient.SqlClient) =>
  Effect.map(
    Effect.exit(sql`INSERT INTO auth_connect_devices DEFAULT VALUES`),
    (exit) => Exit.isSuccess(exit) || !Cause.pretty(exit.cause).includes("ortresd owns"),
  );

/** Starts as the server does, beside an ortresd that gives these answers. */
const start = Effect.fn("start")(function* (
  environment: Record<string, string>,
  answers: {
    readonly takeOver?: Effect.Effect<Answer>;
    readonly begin?: Effect.Effect<null>;
  } = {},
  options: { readonly managed?: boolean; readonly devUrl?: URL } = {},
) {
  const services = yield* Layer.build(
    Layer.mergeAll(
      ServerConfig.layerTest(process.cwd(), { prefix: "ortresd-auth-" }),
      SqlitePersistence.layerMemory,
    ).pipe(Layer.provideMerge(NodeServices.layer)),
  );
  const sql = Context.get(services, SqlClient.SqlClient);
  const config = {
    ...Context.get(services, ServerConfig.ServerConfig),
    devUrl: options.devUrl,
    desktopBootstrapToken: "desktop-token",
  };
  const calls: Array<readonly [string, unknown]> = [];
  const warnings: Array<string> = [];
  const logged: Array<string> = [];
  const logger = Logger.make(({ logLevel, message }) => {
    logged.push(JSON.stringify(message));
    if (logLevel === "Warn") warnings.push(String(message));
  });
  const ortresd = {
    "internal.auth.takeOver": (input: unknown) => {
      calls.push(["takeOver", input]);
      return answers.takeOver ?? Effect.die("asked");
    },
    "internal.auth.begin": (input: unknown) =>
      Effect.gen(function* () {
        calls.push(["begin", input], ["could write", yield* canWrite(sql)]);
        return yield* answers.begin ?? Effect.succeed(null);
      }),
  } as unknown as OrtresdAuthCalls["Service"];
  const exit = yield* Layer.build(
    OrtresdAuth.layerOwner(
      ServerSettings.layerTest(
        {},
        options.managed ? { organization: "Acme", lockedSettings: [] } : undefined,
      ),
      Layer.succeed(OrtresdAuthCalls, ortresd),
    ),
  ).pipe(
    Effect.map((context) => Context.get(context, AuthOwner)),
    Effect.provide(
      Layer.mergeAll(
        Layer.succeedContext(services),
        Layer.succeed(ServerConfig.ServerConfig, config),
        ConfigProvider.layer(ConfigProvider.fromEnv({ env: environment })),
        Logger.layer([logger], { mergeWithExisting: false }),
      ),
    ),
    Effect.exit,
  );
  return {
    owner: Exit.isSuccess(exit) ? exit.value : "ended",
    calls,
    warnings,
    logged,
    config,
    sql,
  };
});

describe("ORTRES_RUST_AUTH", () => {
  it.live("changes nothing when it is not set", () =>
    Effect.gen(function* () {
      for (const value of [{}, { ORTRES_RUST_AUTH: "false" }]) {
        const started = yield* start({ ...ORTRESD_ENV, ...value });
        assert.strictEqual(started.owner, "node");
        assert.deepStrictEqual([started.calls, started.warnings], [[], []]);
        assert.isTrue(yield* canWrite(started.sql));
      }
    }).pipe(Effect.scoped),
  );

  it.live("keeps sign-in when ortresd did not start this server", () =>
    Effect.gen(function* () {
      const started = yield* start({ ORTRES_RUST_AUTH: "1" });
      assert.strictEqual(started.owner, "node");
      assert.deepStrictEqual(started.calls, []);
      assert.include(started.warnings[0], "ortresd did not start this server");
    }).pipe(Effect.scoped),
  );

  it.live("keeps sign-in when ortresd refuses, and says why", () =>
    Effect.gen(function* () {
      const takeOver = Effect.succeed({ owner: "node", reason: "not yet" } as const);
      const started = yield* start(ASKED, { takeOver });
      assert.strictEqual(started.owner, "node");
      assert.deepStrictEqual(started.calls, [
        [
          "takeOver",
          {
            databasePath: started.config.dbPath,
            migrationHead: BUILD_MIGRATION_HEAD,
            keepReason: null,
          },
        ],
      ]);
      assert.include(started.warnings[0], "not yet");
      assert.isTrue(yield* canWrite(started.sql));
    }).pipe(Effect.scoped),
  );

  it.live("keeps sign-in when ortresd is too old to know the question", () =>
    Effect.gen(function* () {
      const started = yield* start(ASKED, { takeOver: Effect.die({ _tag: "OrtresdDefer" }) });
      assert.strictEqual(started.owner, "node");
    }).pipe(Effect.scoped),
  );

  it.live.each([
    ["an administrator's policy applies", { managed: true }],
    ["a development server", { devUrl: new URL("http://127.0.0.1:5173") }],
  ] as const)("tells ortresd that it keeps sign-in: %s", ([reason, options]) =>
    Effect.gen(function* () {
      const kept = Effect.succeed({ owner: "node", reason } as const);
      const started = yield* start(ASKED, { takeOver: kept }, options);
      assert.strictEqual(started.owner, "node");
      assert.strictEqual(started.calls.length, 1);
      const [, asked] = started.calls[0]!;
      assert.include((asked as { readonly keepReason: string }).keepReason, reason);

      const taken = Effect.succeed({ owner: "ortresd" } as const);
      const wrong = yield* start(ASKED, { takeOver: taken }, options);
      assert.strictEqual(wrong.owner, "ended");
      assert.strictEqual(wrong.calls.length, 1);
    }).pipe(Effect.scoped),
  );

  it.live("stops its own writes before it confirms", () =>
    Effect.gen(function* () {
      const started = yield* start(ASKED, { takeOver: Effect.succeed({ owner: "ortresd" }) });
      assert.strictEqual(started.owner, "ortresd");
      const [, begin, couldWrite] = started.calls;
      const { config } = started;
      const { environmentId, ...rest } = begin![1] as Record<string, unknown>;
      assert.isString(environmentId);
      assert.deepStrictEqual(rest, {
        mode: config.mode,
        host: null,
        port: config.port,
        baseDir: config.baseDir,
        stateDir: config.stateDir,
        logsDir: config.logsDir,
        secretsDir: config.secretsDir,
        settingsPath: config.settingsPath,
        hostedAppUrl: "https://app.t3.codes",
        agentApprovalAppUrl: "https://app.t3.codes",
        desktopBootstrapToken: "desktop-token",
        desktopBootstrapSecret: null,
      });
      assert.deepStrictEqual(couldWrite, ["could write", false]);
      assert.notInclude(started.logged.join("\n"), "desktop-token");
      for (const table of ["auth_sessions", "auth_pairing_links", "auth_connect_devices"]) {
        const refused = yield* started.sql
          .unsafe(`INSERT INTO ${table} DEFAULT VALUES`)
          .pipe(Effect.sandbox, Effect.flip);
        assert.include(Cause.pretty(refused), `ortresd owns ${table}`);
      }
      yield* started.sql`CREATE TABLE of_node (id TEXT)`;
      yield* started.sql`INSERT INTO of_node VALUES ('row')`;
    }).pipe(Effect.scoped),
  );

  it.live("ends when an answer is lost, as ortresd may own sign-in by then", () =>
    Effect.gen(function* () {
      const lost = Effect.die("the answer was lost");
      const unasked = yield* start(ASKED, { takeOver: lost });
      assert.strictEqual(unasked.owner, "ended");
      assert.strictEqual(unasked.calls.length, 1);
      const unconfirmed = yield* start(ASKED, {
        takeOver: Effect.succeed({ owner: "ortresd" }),
        begin: lost,
      });
      assert.strictEqual(unconfirmed.owner, "ended");
    }).pipe(Effect.scoped),
  );
});

it.effect("builds the sign-in of the process that owns it", () =>
  Effect.gen(function* () {
    const built: Array<string> = [];
    const layerOf = (owner: string) =>
      Layer.effectDiscard(Effect.sync(() => void built.push(owner)));
    const layer = layerByOwner(layerOf("node"), layerOf("ortresd"));
    yield* Layer.build(layer);
    yield* Layer.build(layer).pipe(Effect.provideService(AuthOwner, "ortresd"));
    assert.deepStrictEqual(built, ["node", "ortresd"]);
  }).pipe(Effect.scoped),
);

it.effect("keeps this server from the secrets of sign-in and Connect once ortresd has them", () =>
  Effect.gen(function* () {
    const layerConfig = ServerConfig.layerTest(process.cwd(), { prefix: "ortresd-auth-" });
    const services = yield* Layer.build(
      ServerSecretStore.layer.pipe(
        Layer.provideMerge(Layer.merge(layerConfig, SecureRandom.layerWebCrypto)),
        Layer.provideMerge(NodeServices.layer),
      ),
    );
    const secrets = Context.get(services, ServerSecretStore.ServerSecretStore);
    const { secretsDir } = Context.get(services, ServerConfig.ServerConfig);
    const value = new Uint8Array([1, 2, 3]);
    yield* secrets.set("server-signing-key", value);

    // The store was built before it was settled who owns sign-in.
    yield* OrtresdAuth.leaveSecrets(secretsDir);
    const refused = yield* Effect.all([
      Effect.flip(secrets.set("server-signing-key", value)),
      Effect.flip(secrets.create("dpop-proof-a", value)),
      Effect.flip(secrets.remove("server-signing-key")),
      Effect.flip(secrets.getOrCreateRandom("dpop-proof-b", 32)),
      ...["mint-jti", "mint-nonce", "health-jti", "health-nonce"].map((kind) =>
        Effect.flip(secrets.create(`cloud-${kind}-a`, value)),
      ),
    ]);
    assert.deepStrictEqual(
      refused.map((error) => error._tag),
      [
        "SecretStorePersistError",
        "SecretStorePersistError",
        "SecretStoreRemoveError",
        "SecretStorePersistError",
        ...Array.from({ length: 4 }, () => "SecretStorePersistError"),
      ],
    );
    assert.deepStrictEqual(yield* secrets.getOrCreateRandom("server-signing-key", 32), value);
    for (const name of [
      "cloud-cli-desired-link",
      "cloud-cli-oauth-token",
      "cloud-endpoint-confirmed-origin",
      "cloud-endpoint-http2-fallback",
      "cloud-endpoint-runtime-config",
      "cloud-hold-webhooks-while-offline",
      "cloud-link-ed25519-key-pair",
      "cloud-link-revoked",
      "cloud-linked-user-id",
      "cloud-mint-ed25519-public-key",
      "cloud-publish-agent-activity",
      "cloud-relay-environment-credential",
      "cloud-relay-issuer",
      "cloud-relay-url",
    ]) {
      assert.strictEqual(
        (yield* Effect.flip(secrets.set(name, value)))._tag,
        "SecretStorePersistError",
      );
      assert.strictEqual((yield* Effect.flip(secrets.remove(name)))._tag, "SecretStoreRemoveError");
    }
    yield* secrets.set("mcp-oauth-signing-key", value);
  }).pipe(Effect.scoped),
);
