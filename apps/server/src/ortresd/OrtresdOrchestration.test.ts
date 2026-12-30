import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, describe, it } from "@effect/vitest";
import { InferenceServerId, ProviderDriverKind, ProviderInstanceId } from "@ortres/contracts";
import * as Cause from "effect/Cause";
import * as ConfigProvider from "effect/ConfigProvider";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Logger from "effect/Logger";
import * as Path from "effect/Path";
import * as SqlClient from "effect/sql/SqlClient";

import * as ServerConfig from "../config.ts";
import { ThreadsOwner } from "../orchestration-v2/ThreadsOwner.ts";
import { BUILD_MIGRATION_HEAD } from "../persistence/databaseMigrationHead.ts";
import * as SqlitePersistence from "../persistence/Sqlite.ts";
import * as ServerSettings from "../serverSettings.ts";
import * as OrtresdInternalTestkit from "./OrtresdInternalTestkit.ts";
import * as OrtresdOrchestration from "./OrtresdOrchestration.ts";

type Answer =
  | { readonly owner: "node"; readonly reason: string }
  | { readonly owner: "ortresd"; readonly backup: string };

const fakeOrtresd = Effect.fn("fakeOrtresd")(function* (answer: Effect.Effect<Answer>) {
  const asked: Array<unknown> = [];
  const { environment, sockets } = yield* OrtresdInternalTestkit.serveFake({
    "internal.orchestration.takeOver": (input) => {
      asked.push(input);
      return answer;
    },
  });
  return { environment, asked, sockets };
});

const replayInstance = {
  [ProviderInstanceId.make("replay")]: {
    driver: ProviderDriverKind.make("acpRegistry"),
    enabled: true,
  },
};

/** Starts as the server does, over a home where ortresd made a backup before when `backedUp`. */
const start = Effect.fn("start")(function* (
  environment: Record<string, string>,
  options: {
    readonly backedUp?: boolean;
    /** The last server of the home was an ortresd without Node. */
    readonly withoutNodeBefore?: boolean;
    readonly settings?: Parameters<typeof ServerSettings.layerTest>[0];
    readonly managed?: boolean;
    /** The provider instance of each thread; a leading `-` marks a deleted one. */
    readonly threads?: ReadonlyArray<string>;
    readonly legacyThread?: boolean;
  } = {},
) {
  const services = yield* Layer.build(
    Layer.mergeAll(
      ServerConfig.layerTest(process.cwd(), { prefix: "ortresd-orchestration-" }),
      SqlitePersistence.layerMemory,
    ).pipe(Layer.provideMerge(NodeServices.layer)),
  );
  const sql = Context.get(services, SqlClient.SqlClient);
  const at = "2026-01-01T00:00:00.000Z";
  for (const [index, thread] of (options.threads ?? []).entries()) {
    yield* sql`
      INSERT INTO orchestration_v2_projection_threads (
        thread_id, project_id, title, default_provider, provider_instance_id, runtime_mode,
        interaction_mode, created_at, updated_at, deleted_at, payload_json
      ) VALUES (
        ${`thread-${index}`}, 'project', 'Thread', 'acpRegistry', ${thread.replace(/^-/, "")},
        'full-access', 'default', ${at}, ${at}, ${thread.startsWith("-") ? at : null}, '{}'
      )
    `;
  }
  if (options.legacyThread) {
    yield* sql`
      INSERT INTO orchestration_v2_legacy_imports (thread_id, source_updated_at, shell_imported_at)
      VALUES ('old', ${at}, ${at})
    `;
  }
  const fs = Context.get(services, FileSystem.FileSystem);
  const path = Context.get(services, Path.Path);
  const { dbPath } = Context.get(services, ServerConfig.ServerConfig);
  const home = path.dirname(dbPath);
  const folder = path.join(home, "orchestration-backups");
  if (options.backedUp) {
    yield* fs.makeDirectory(folder, { recursive: true });
    yield* fs.writeFileString(path.join(folder, "statev2-1.sqlite"), "backup");
    yield* fs.writeFileString(path.join(folder, "current.json"), "{}");
  }
  if (options.withoutNodeBefore) {
    yield* fs.writeFileString(path.join(home, "server-owner-kind.json"), "{}");
  }
  const files = fs
    .readDirectory(home, { recursive: true })
    .pipe(Effect.map((names) => names.map((name) => name.replaceAll("\\", "/")).toSorted()));
  const before = yield* files;
  const warnings: Array<string> = [];
  const logger = Logger.make(({ logLevel, message }) => {
    if (logLevel === "Warn") warnings.push(String(message));
  });
  const exit = yield* Layer.build(
    OrtresdOrchestration.layerOwner(
      ServerSettings.layerTest(
        options.settings ?? { providerInstances: replayInstance },
        options.managed ? { organization: "Acme", lockedSettings: [] } : undefined,
      ),
    ),
  ).pipe(
    Effect.map((context) => Context.get(context, ThreadsOwner)),
    Effect.provide(
      Layer.mergeAll(
        Layer.succeedContext(services),
        ConfigProvider.layer(ConfigProvider.fromEnv({ env: environment })),
        Logger.layer([logger], { mergeWithExisting: false }),
      ),
    ),
    Effect.exit,
  );
  return {
    exit,
    owner: Exit.isSuccess(exit) ? exit.value : undefined,
    warnings,
    before,
    after: yield* files,
    dbPath,
    sql,
  };
});

describe("ORTRES_RUST_ORCHESTRATOR", () => {
  it.live("changes nothing when it is not set: ortresd is not asked and no file is touched", () =>
    Effect.gen(function* () {
      const ortresd = yield* fakeOrtresd(Effect.die("asked"));
      for (const value of [{}, { ORTRES_RUST_ORCHESTRATOR: "false" }]) {
        const started = yield* start({ ...ortresd.environment, ...value });
        assert.strictEqual(started.owner, "node");
        assert.deepStrictEqual(started.warnings, []);
        assert.deepStrictEqual(started.after, started.before);
      }
      assert.deepStrictEqual(ortresd.asked, []);
      assert.strictEqual(ortresd.sockets(), 0);
    }).pipe(Effect.scoped),
  );

  it.live("warns and keeps the threads when ortresd did not start this server", () =>
    Effect.gen(function* () {
      const started = yield* start({ ORTRES_RUST_ORCHESTRATOR: "1" });
      assert.isTrue(Exit.isSuccess(started.exit));
      assert.strictEqual(started.warnings.length, 1);
      assert.include(started.warnings[0], "ortresd did not start this server");
    }).pipe(Effect.scoped),
  );

  it.live("keeps the threads when ortresd refuses, and says why", () =>
    Effect.gen(function* () {
      const ortresd = yield* fakeOrtresd(Effect.succeed({ owner: "node", reason: "disk full" }));
      const started = yield* start({ ...ortresd.environment, ORTRES_RUST_ORCHESTRATOR: "1" });
      assert.isTrue(Exit.isSuccess(started.exit));
      assert.deepStrictEqual(ortresd.asked, [
        { databasePath: started.dbPath, migrationHead: BUILD_MIGRATION_HEAD },
      ]);
      assert.isTrue(started.warnings.some((warning) => warning.includes("disk full")));
    }).pipe(Effect.scoped),
  );

  it.live("never starts an orchestrator without knowing that ortresd runs none", () =>
    Effect.gen(function* () {
      const ortresd = yield* fakeOrtresd(Effect.die("the answer was lost"));
      const started = yield* start(
        { ...ortresd.environment, ORTRES_RUST_ORCHESTRATOR: "1" },
        { backedUp: true },
      );
      assert.isTrue(Exit.isFailure(started.exit));
      assert.deepStrictEqual(started.after, started.before);
    }).pipe(Effect.scoped),
  );

  it.live("leaves the threads to ortresd when it can run all of them", () =>
    Effect.gen(function* () {
      const ortresd = yield* fakeOrtresd(Effect.succeed({ owner: "ortresd", backup: "/backup" }));
      const started = yield* start(
        { ...ortresd.environment, ORTRES_RUST_ORCHESTRATOR: "1" },
        { backedUp: true, threads: ["replay", "-codex"] },
      );
      assert.strictEqual(started.owner, "ortresd");
      assert.deepStrictEqual(started.warnings, []);
      assert.deepStrictEqual(started.after, started.before);
    }).pipe(Effect.scoped),
  );

  it.live("leaves the threads of an OpenCode linked to a model server to ortresd", () =>
    Effect.gen(function* () {
      const ortresd = yield* fakeOrtresd(Effect.succeed({ owner: "ortresd", backup: "/backup" }));
      const opencode = ProviderInstanceId.make("opencode");
      const server = InferenceServerId.make("local");
      const started = yield* start(
        { ...ortresd.environment, ORTRES_RUST_ORCHESTRATOR: "1" },
        {
          settings: {
            inferenceServers: {
              [server]: { baseUrl: "http://127.0.0.1:1", apiKey: "", enabled: true },
            },
            providerInstances: {
              [opencode]: {
                driver: ProviderDriverKind.make("opencode"),
                enabled: true,
                inferenceServerId: server,
              },
            },
          },
          threads: ["opencode"],
        },
      );
      assert.strictEqual(started.owner, "ortresd");
    }).pipe(Effect.scoped),
  );

  it.live("leaves the threads of Claude to ortresd", () =>
    Effect.gen(function* () {
      const ortresd = yield* fakeOrtresd(Effect.succeed({ owner: "ortresd", backup: "/backup" }));
      const claude = ProviderInstanceId.make("claude_work");
      const driver = ProviderDriverKind.make("claudeAgent");
      const started = yield* start(
        { ...ortresd.environment, ORTRES_RUST_ORCHESTRATOR: "1" },
        {
          settings: { providerInstances: { [claude]: { driver, enabled: true } } },
          threads: ["claude_work"],
        },
      );
      assert.strictEqual(started.owner, "ortresd");
    }).pipe(Effect.scoped),
  );

  it.live("refuses this server's own writes to the threads, and nothing else", () =>
    Effect.gen(function* () {
      const archive = (sql: SqlClient.SqlClient) => sql`
        UPDATE orchestration_v2_projection_threads SET archived_at = updated_at
      `;
      const ortresd = yield* fakeOrtresd(Effect.succeed({ owner: "ortresd", backup: "/backup" }));
      const { sql } = yield* start(
        { ...ortresd.environment, ORTRES_RUST_ORCHESTRATOR: "1" },
        { threads: ["replay"] },
      );
      for (const write of [
        archive(sql),
        sql`DELETE FROM orchestration_v2_projection_threads`,
        sql`
          INSERT OR IGNORE INTO orchestration_v2_turn_item_positions (thread_id, turn_item_id, ordinal)
          VALUES ('thread-0', 'item', 1)
        `,
      ]) {
        const refused = yield* write.pipe(Effect.sandbox, Effect.flip);
        assert.include(Cause.pretty(refused), "ortresd owns orchestration_v2_");
      }
      yield* sql`CREATE TABLE of_node (id TEXT)`;
      yield* sql`INSERT INTO of_node VALUES ('row')`;

      const alone = yield* start({}, { threads: ["replay"] });
      yield* archive(alone.sql);
    }).pipe(Effect.scoped),
  );

  it.live("leaves Codex threads to ortresd too, but never those of a Codex that is off", () =>
    Effect.gen(function* () {
      const codex = ProviderInstanceId.make("codex");
      const driver = ProviderDriverKind.make("codex");
      for (const [enabled, owner] of [
        [true, "ortresd"],
        [false, "node"],
        [undefined, "node"],
      ] as const) {
        const ortresd = yield* fakeOrtresd(Effect.succeed({ owner: "ortresd", backup: "/backup" }));
        const instance = enabled === undefined ? { driver } : { driver, enabled };
        const started = yield* start(
          { ...ortresd.environment, ORTRES_RUST_ORCHESTRATOR: "1" },
          {
            settings: { providerInstances: { ...replayInstance, [codex]: instance } },
            threads: ["replay", "codex"],
          },
        );
        assert.strictEqual(started.owner, owner, `enabled: ${enabled}`);
      }
    }).pipe(Effect.scoped),
  );

  const unknown = ProviderInstanceId.make("other_build");
  const unknownKind = ProviderDriverKind.make("driverOfAnotherBuild");
  it.live.each([
    [
      "a provider it cannot run is on",
      "provider other_build is on",
      {
        settings: {
          providerInstances: {
            ...replayInstance,
            [unknown]: { driver: unknownKind, enabled: true },
          },
        },
      },
    ],
    [
      "one would be turned on at startup",
      "provider other_build is on",
      {
        settings: {
          providerInstances: { ...replayInstance, [unknown]: { driver: unknownKind } },
        },
      },
    ],
    [
      "a thread uses another provider",
      "a thread uses the provider cursor",
      { threads: ["replay", "cursor"] },
    ],
    [
      "a thread uses a provider that is off",
      "a thread uses the provider replay",
      {
        settings: {
          providerInstances: {
            [ProviderInstanceId.make("replay")]: {
              driver: ProviderDriverKind.make("acpRegistry"),
              enabled: false,
            },
          },
        },
        threads: ["replay"],
      },
    ],
    ["old threads are not imported yet", "still to be imported", { legacyThread: true }],
    ["a policy applies", "administrator's policy", { managed: true }],
  ] as ReadonlyArray<readonly [string, string, Parameters<typeof start>[1]]>)(
    "keeps the threads without asking ortresd when %s",
    ([, reason, options]) =>
      Effect.gen(function* () {
        const ortresd = yield* fakeOrtresd(Effect.die("asked"));
        const started = yield* start(
          { ...ortresd.environment, ORTRES_RUST_ORCHESTRATOR: "1" },
          options,
        );
        assert.strictEqual(started.owner, "node");
        assert.deepStrictEqual(ortresd.asked, []);
        assert.isTrue(
          started.warnings.some((warning) => warning.includes(reason)),
          started.warnings.join(" | "),
        );
      }).pipe(Effect.scoped),
  );

  it.live("makes the next takeover and the next server without Node copy again", () =>
    Effect.gen(function* () {
      const started = yield* start({}, { backedUp: true, withoutNodeBefore: true });
      assert.include(started.before, "orchestration-backups/current.json");
      assert.deepStrictEqual(
        started.after,
        started.before.filter(
          (name) => !name.endsWith("current.json") && name !== "server-owner-kind.json",
        ),
      );
    }).pipe(Effect.scoped),
  );
});

describe("orchestrationSettings", () => {
  it.effect("gives ortresd the settings without a saved secret", () =>
    Effect.gen(function* () {
      const { orchestrationSettings } = yield* OrtresdOrchestration.makeHandlers;
      const answer = JSON.stringify(yield* orchestrationSettings());
      assert.include(answer, "http://localhost:1234/v1");
      assert.include(answer, '"promptSuggestionsEnabled"');
      assert.notInclude(answer, "saved-key");
    }).pipe(
      Effect.provide(
        ServerSettings.layerTest({
          inferenceServers: {
            [InferenceServerId.make("local")]: {
              enabled: true,
              baseUrl: "http://localhost:1234/v1",
              apiKey: "saved-key",
            },
          },
        }),
      ),
    ),
  );
});
