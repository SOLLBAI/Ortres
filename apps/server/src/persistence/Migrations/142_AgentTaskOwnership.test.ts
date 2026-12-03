import { assert, describe, it } from "@effect/vitest";
import * as NodeSqliteClient from "@t3tools/shared/nodeSqliteClient";
import * as Effect from "effect/Effect";
import * as SqlClient from "effect/sql/SqlClient";

import { runMigrations } from "../Migrations.ts";

const now = "2026-12-02T00:00:00.000Z";

describe("142_AgentTaskOwnership", () => {
  it.effect("adds team ownership and confirmation without touching existing tasks", () =>
    Effect.gen(function* () {
      const sql = yield* SqlClient.SqlClient;
      yield* runMigrations({ toMigrationInclusive: 141 });

      yield* sql`
        INSERT INTO agent_tasks (
          task_id, project_id, title, description, status, priority, phase, sort_index,
          dependencies_json, artifacts_json, criteria_json, created_at, updated_at,
          created_by_json, updated_by_json
        ) VALUES (
          'existing-task', 'project-1', 'Existing task', '', 'todo', 'medium',
          'implementation', 0, '[]', '[]', '[]', ${now}, ${now}, '{}', '{}'
        )
      `;

      assert.deepStrictEqual(yield* runMigrations({ toMigrationInclusive: 142 }), [
        [142, "AgentTaskOwnership"],
      ]);
      assert.deepStrictEqual(yield* runMigrations({ toMigrationInclusive: 142 }), []);

      const rows = yield* sql<{
        readonly task_id: string;
        readonly team_id: string | null;
        readonly requires_confirmation: number;
        readonly confirmed_at: string | null;
        readonly needs_user: number;
      }>`
        SELECT task_id, team_id, requires_confirmation, confirmed_at, needs_user
        FROM agent_tasks
      `;
      assert.deepStrictEqual(rows, [
        {
          task_id: "existing-task",
          team_id: null,
          requires_confirmation: 0,
          confirmed_at: null,
          needs_user: 0,
        },
      ]);
    }).pipe(Effect.provide(NodeSqliteClient.layer({ filename: ":memory:" }))),
  );
});
