import * as NodeSqlite from "node:sqlite";

import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, it } from "@effect/vitest";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Path from "effect/Path";

import { migrateDevDb } from "./migrate-dev-db.ts";

const setup = Effect.fn("setup")(function* () {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const root = yield* fs.makeTempDirectoryScoped({ prefix: "migrate-dev-db-" });
  const live = path.join(root, "live");
  const source = path.join(live, "userdata/statev2.sqlite");
  yield* fs.makeDirectory(path.dirname(source), { recursive: true });
  yield* fs.copyFile(
    path.join(import.meta.dirname, "fixtures/desktop-launch/statev2.sqlite"),
    source,
  );
  const threads = (file: string) => {
    const database = new NodeSqlite.DatabaseSync(file, { readOnly: true });
    try {
      return database
        .prepare("SELECT thread_id FROM orchestration_v2_projection_threads ORDER BY thread_id")
        .all()
        .map((row) => String(row.thread_id));
    } finally {
      database.close();
    }
  };
  const input = { projects: 5, threadsPerProject: 10, liveHomes: [live] };
  return { live, source, threads, input, dev: path.join(root, "dev") };
});

it.layer(NodeServices.layer)("migrate-dev-db", (it) => {
  it.effect("copies stopped threads and leaves the source as it was", () =>
    Effect.gen(function* () {
      const { source, threads, input, dev } = yield* setup();
      const before = threads(source);
      const result = yield* migrateDevDb({ ...input, baseDir: dev });
      assert.deepStrictEqual(threads(result.databasePath), before);
      assert.isAbove(before.length, 0);
      assert.deepStrictEqual(threads(source), before);
    }),
  );

  it.effect("leaves out a thread that a server would continue by itself", () =>
    Effect.gen(function* () {
      const { source, threads, input, dev } = yield* setup();
      const database = new NodeSqlite.DatabaseSync(source);
      const [threadId = ""] = threads(source);
      database
        .prepare(
          "UPDATE orchestration_v2_projection_threads SET payload_json = json_set(payload_json, '$.limitRecovery', json('{}')) WHERE thread_id = ?",
        )
        .run(threadId);
      database.close();
      const result = yield* migrateDevDb({ ...input, baseDir: dev });
      assert.notInclude(threads(result.databasePath), threadId);
      assert.lengthOf(threads(result.databasePath), threads(source).length - 1);
    }),
  );

  it.effect("refuses to replace a live database", () =>
    Effect.gen(function* () {
      const { live, input } = yield* setup();
      const error = yield* migrateDevDb({ ...input, baseDir: live }).pipe(Effect.flip);
      assert.include(error.message, "Refusing to replace the live Ortres database");
    }),
  );
});
