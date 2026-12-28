import { assert, it } from "@effect/vitest";
import * as NodeServices from "@effect/platform-node/NodeServices";
import type { DatabaseStorageStatus } from "@ortres/contracts";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Stream from "effect/Stream";
import { RpcTest } from "effect/rpc";

import * as ServerConfig from "../config.ts";
import * as ProjectionMaintenance from "../orchestration-v2/ProjectionMaintenance.ts";
import * as DatabaseStorage from "../persistence/DatabaseStorage.ts";
import * as Sqlite from "../persistence/Sqlite.ts";
import * as OrtresdDatabaseStorage from "./OrtresdDatabaseStorage.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";
import * as OrtresdInternalTestkit from "./OrtresdInternalTestkit.ts";

const THERE: DatabaseStorageStatus = {
  databaseBytes: 8192,
  reclaimableBytes: 0,
  incrementalVacuumEnabled: true,
  compactCommand: "from ortresd",
  canReclaim: true,
};

/** Runs `use` over a fake ortresd; `calls` is what it was asked. */
const run = Effect.fn("run")(function* <A, E>(
  ortresdOwns: boolean,
  use: Effect.Effect<A, E, DatabaseStorage.DatabaseStorage | ServerConfig.ServerConfig>,
) {
  const calls: Array<unknown> = [];
  let restarts = 0;
  const client = yield* RpcTest.makeClient(OrtresdInternal.OrtresdInternalRpcs, {
    disableFatalDefects: true,
  }).pipe(
    Effect.provide(
      OrtresdInternal.OrtresdInternalRpcs.toLayer({
        ...OrtresdInternalTestkit.tableDeferrals,
        "internal.databaseStorage.activate": (input: { readonly canRestart: boolean }) => {
          calls.push(["activate", input.canRestart]);
          return ortresdOwns ? Effect.succeed(null) : Effect.die({ _tag: "OrtresdDefer" });
        },
        "internal.databaseStorage.status": () => Stream.succeed(THERE),
        "internal.databaseStorage.requestReclaim": () =>
          Effect.sync(() => {
            calls.push("requestReclaim");
            return null;
          }),
      } as never),
    ),
  );
  const answer = yield* use.pipe(
    Effect.provide(
      OrtresdDatabaseStorage.layerOrtresd.pipe(
        Layer.provide(Layer.succeed(OrtresdInternal.OrtresdInternal, client)),
        Layer.provide(ProjectionMaintenance.layer),
        Layer.provide(
          Layer.succeed(
            DatabaseStorage.ServerRestart,
            Effect.sync(() => {
              restarts += 1;
            }),
          ),
        ),
        Layer.provide(Sqlite.layerMemory),
        Layer.provideMerge(
          ServerConfig.layerTest(process.cwd(), { prefix: "ortresd-database-storage-" }),
        ),
        Layer.provide(NodeServices.layer),
      ),
    ),
  );
  return { answer, calls, restarts: () => restarts };
});

const firstStatus = Effect.gen(function* () {
  const storage = yield* DatabaseStorage.DatabaseStorage;
  return yield* storage.status.pipe(
    Stream.filter((status) => status !== null),
    Stream.runHead,
    Effect.map(Option.getOrNull),
  );
});

it.effect("shows ortresd's accounting and asks it for the repair", () =>
  Effect.gen(function* () {
    const { answer, calls, restarts } = yield* run(
      true,
      Effect.gen(function* () {
        const status = yield* firstStatus;
        yield* (yield* DatabaseStorage.DatabaseStorage).requestReclaim;
        return status;
      }),
    );
    assert.deepEqual(answer, THERE);
    assert.deepEqual(calls, [["activate", true], "requestReclaim"]);
    // Only ortresd's own request restarts this server.
    assert.equal(restarts(), 0);
    const handlers = yield* OrtresdDatabaseStorage.makeHandlers;
    yield* handlers.databaseStorageRestart();
    assert.equal(restarts(), 1);
  }),
);

it.effect("maintains the database here when ortresd defers", () =>
  Effect.gen(function* () {
    const { answer, calls } = yield* run(
      false,
      Effect.flatMap(DatabaseStorage.DatabaseStorage, (storage) =>
        storage.requestReclaim.pipe(Effect.flip),
      ),
    );
    assert.equal(answer.reason, "This database already shrinks on its own. Nothing to reclaim.");
    assert.deepEqual(calls, [["activate", true]]);
  }),
);
