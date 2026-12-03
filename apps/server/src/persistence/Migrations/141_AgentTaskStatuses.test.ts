import { assert, it } from "@effect/vitest";
import * as NodeSqliteClient from "@t3tools/shared/nodeSqliteClient";
import * as Effect from "effect/Effect";
import * as SqlClient from "effect/sql/SqlClient";

import { runMigrations } from "../Migrations.ts";

const now = "2026-12-02T00:00:00.000Z";
const systemActor = JSON.stringify({ type: "system", label: "migration" });

/** A task row with the shape migration 139 created. */
const task = (
  id: string,
  status: string,
  overrides: { readonly completedAt?: string | null } = {},
) => ({
  id,
  status,
  completedAt: overrides.completedAt,
});

const layer = it.layer(NodeSqliteClient.layer({ filename: ":memory:" }));

layer("141_AgentTaskStatuses", (it) => {
  it.effect("migrates removed statuses and records the move", () =>
    Effect.gen(function* () {
      const sql = yield* SqlClient.SqlClient;
      yield* runMigrations({ toMigrationInclusive: 140 });

      const fixtures = [
        task("backlog-task", "backlog"),
        task("completed-task", "completed", { completedAt: now }),
        task("completed-undated", "completed", { completedAt: null }),
        task("todo-task", "todo"),
        task("blocked-task", "blocked"),
      ];
      for (const fixture of fixtures) {
        yield* sql`
          INSERT INTO agent_tasks (
            task_id, project_id, title, description, status, priority, phase, sort_index,
            dependencies_json, artifacts_json, criteria_json, created_at, completed_at,
            updated_at, created_by_json, updated_by_json
          ) VALUES (
            ${fixture.id}, 'project-1', ${fixture.id}, '', ${fixture.status}, 'medium',
            'implementation', 0, '[]', '[]', '[]', ${now}, ${fixture.completedAt ?? null},
            ${now}, '{}', '{}'
          )
        `;
      }

      assert.deepStrictEqual(yield* runMigrations({ toMigrationInclusive: 141 }), [
        [141, "AgentTaskStatuses"],
      ]);
      // Running again is a no-op, so a database that already migrated is stable.
      assert.deepStrictEqual(yield* runMigrations({ toMigrationInclusive: 141 }), []);

      const rows = yield* sql<{ readonly task_id: string; readonly status: string }>`
        SELECT task_id, status FROM agent_tasks ORDER BY task_id
      `;
      assert.deepStrictEqual(
        rows.map((row) => [row.task_id, row.status]),
        [
          ["backlog-task", "todo"],
          ["blocked-task", "blocked"],
          ["completed-task", "cancelled"],
          ["completed-undated", "cancelled"],
          ["todo-task", "todo"],
        ],
      );

      // No task was dropped: five rows in, five rows out.
      assert.deepStrictEqual(
        yield* sql<{ readonly count: number }>`
        SELECT COUNT(*) AS count FROM agent_tasks
      `,
        [{ count: 5 }],
      );

      const updates = yield* sql<{
        readonly task_id: string;
        readonly status: string;
        readonly message: string;
        readonly actor_json: string;
      }>`
        SELECT task_id, status, message, actor_json FROM agent_task_updates ORDER BY task_id
      `;
      assert.deepStrictEqual(
        updates.map((row) => [row.task_id, row.status, row.message]),
        [
          ["backlog-task", "todo", "Moved to To do; the backlog status was removed."],
          ["completed-task", "cancelled", "Moved to Cancelled; the completed status was removed."],
          [
            "completed-undated",
            "cancelled",
            "Moved to Cancelled; the completed status was removed.",
          ],
        ],
      );
      assert.equal(updates[0]?.actor_json, systemActor);
    }),
  );
});
