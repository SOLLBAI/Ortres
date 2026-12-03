import { assert, it } from "@effect/vitest";
import * as NodeSqliteClient from "@t3tools/shared/nodeSqliteClient";
import * as Effect from "effect/Effect";
import * as SqlClient from "effect/sql/SqlClient";

import { runMigrations } from "../Migrations.ts";

const layer = it.layer(NodeSqliteClient.layer({ filename: ":memory:" }));

layer("143_TeamWorkspaces", (it) => {
  it.effect("creates one document table per project", () =>
    Effect.gen(function* () {
      yield* runMigrations({ toMigrationInclusive: 141 });
      const sql = yield* SqlClient.SqlClient;

      const before = yield* sql<{ name: string }>`
        SELECT name FROM sqlite_master
        WHERE type = 'table' AND name = 'agent_team_workspaces'
      `;
      assert.deepStrictEqual(before, []);

      assert.deepStrictEqual(yield* runMigrations({ toMigrationInclusive: 143 }), [
        [143, "TeamWorkspaces"],
      ]);
      assert.deepStrictEqual(yield* runMigrations({ toMigrationInclusive: 143 }), []);

      const after = yield* sql<{ name: string }>`
        SELECT name FROM sqlite_master
        WHERE type = 'table' AND name = 'agent_team_workspaces'
      `;
      assert.deepStrictEqual(after, [{ name: "agent_team_workspaces" }]);
    }),
  );
});
