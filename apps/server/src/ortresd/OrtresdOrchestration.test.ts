import * as NodeHttpServer from "@effect/platform-node/NodeHttpServer";
import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, describe, it } from "@effect/vitest";
import { InferenceServerId } from "@ortres/contracts";
import * as ConfigProvider from "effect/ConfigProvider";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Logger from "effect/Logger";
import * as Path from "effect/Path";
import { HttpRouter, HttpServer, HttpServerRequest } from "effect/http";
import { RpcSerialization, RpcServer } from "effect/rpc";

import * as ServerConfig from "../config.ts";
import { BUILD_MIGRATION_HEAD } from "../persistence/databaseMigrationHead.ts";
import * as ServerSettings from "../serverSettings.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";
import * as OrtresdInternalTestkit from "./OrtresdInternalTestkit.ts";
import * as OrtresdOrchestration from "./OrtresdOrchestration.ts";

const SECRET = "sidecar-secret";
type Answer =
  | { readonly owner: "node"; readonly reason: string }
  | { readonly owner: "ortresd"; readonly backup: string };

const fakeOrtresd = Effect.fn("fakeOrtresd")(function* (answer: Effect.Effect<Answer>) {
  const asked: Array<unknown> = [];
  let sockets = 0;
  const layerHandlers = OrtresdInternal.OrtresdInternalRpcs.toLayer({
    ...OrtresdInternalTestkit.tableDeferrals,
    ...OrtresdInternalTestkit.vcsDeferrals,
    "internal.orchestration.takeOver": (input) => {
      asked.push(input);
      return answer;
    },
  });
  const services = yield* Layer.build(
    HttpRouter.serve(
      HttpRouter.add(
        "GET",
        "/internal",
        Effect.gen(function* () {
          const request = yield* HttpServerRequest.HttpServerRequest;
          assert.strictEqual(request.headers["x-ortres-sidecar"], SECRET);
          sockets += 1;
          return yield* yield* RpcServer.toHttpEffectWebsocket(OrtresdInternal.OrtresdInternalRpcs);
        }).pipe(Effect.provide(Layer.mergeAll(layerHandlers, RpcSerialization.layerJson))),
      ),
      { disableListenLog: true },
    ).pipe(Layer.provideMerge(NodeHttpServer.layerTest)),
  );
  const origin = HttpServer.formatAddress(Context.get(services, HttpServer.HttpServer).address);
  return {
    environment: {
      ORTRES_ORTRESD_URL: `${origin.replace(/^http/, "ws")}/internal`,
      ORTRES_SIDECAR_SECRET: SECRET,
    },
    asked,
    sockets: () => sockets,
  };
});

/** Starts as the server does, over a home where ortresd made a backup before when `backedUp`. */
const start = Effect.fn("start")(function* (
  environment: Record<string, string>,
  options: { readonly backedUp?: boolean } = {},
) {
  const services = yield* Layer.build(
    ServerConfig.layerTest(process.cwd(), { prefix: "ortresd-orchestration-" }).pipe(
      Layer.provideMerge(NodeServices.layer),
    ),
  );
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
  const files = fs
    .readDirectory(home, { recursive: true })
    .pipe(Effect.map((names) => names.map((name) => name.replaceAll("\\", "/")).toSorted()));
  const before = yield* files;
  const warnings: Array<string> = [];
  const logger = Logger.make(({ logLevel, message }) => {
    if (logLevel === "Warn") warnings.push(String(message));
  });
  const exit = yield* Layer.build(OrtresdOrchestration.layerOwner).pipe(
    Effect.provide(
      Layer.mergeAll(
        Layer.succeedContext(services),
        ConfigProvider.layer(ConfigProvider.fromEnv({ env: environment })),
        Logger.layer([logger], { mergeWithExisting: false }),
      ),
    ),
    Effect.exit,
  );
  return { exit, warnings, before, after: yield* files, dbPath };
});

describe("ORTRES_RUST_ORCHESTRATOR", () => {
  it.live("changes nothing when it is not set: ortresd is not asked and no file is touched", () =>
    Effect.gen(function* () {
      const ortresd = yield* fakeOrtresd(Effect.die("asked"));
      for (const value of [{}, { ORTRES_RUST_ORCHESTRATOR: "false" }]) {
        const started = yield* start({ ...ortresd.environment, ...value });
        assert.isTrue(Exit.isSuccess(started.exit));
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
      for (const answer of [
        Effect.die("the answer was lost"),
        Effect.succeed({ owner: "ortresd", backup: "/backup" } as const),
      ]) {
        const ortresd = yield* fakeOrtresd(answer);
        const started = yield* start(
          { ...ortresd.environment, ORTRES_RUST_ORCHESTRATOR: "1" },
          { backedUp: true },
        );
        assert.isTrue(Exit.isFailure(started.exit));
        assert.deepStrictEqual(started.after, started.before);
      }
    }).pipe(Effect.scoped),
  );

  it.live("makes the next takeover back up again once this server owned the threads", () =>
    Effect.gen(function* () {
      const started = yield* start({}, { backedUp: true });
      assert.include(started.before, "orchestration-backups/current.json");
      assert.deepStrictEqual(
        started.after,
        started.before.filter((name) => !name.endsWith("current.json")),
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
