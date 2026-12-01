import * as Effect from "effect/Effect";
import * as SqlClient from "effect/sql/SqlClient";

export default Effect.gen(function* () {
  const sql = yield* SqlClient.SqlClient;

  // Scheduling metadata, kept separate from execution status. All four are
  // optional so an existing task decodes as unscheduled rather than failing.
  yield* sql`
    ALTER TABLE agent_tasks ADD COLUMN scheduled_start TEXT
  `;

  yield* sql`
    ALTER TABLE agent_tasks ADD COLUMN scheduled_end TEXT
  `;

  yield* sql`
    ALTER TABLE agent_tasks ADD COLUMN timezone TEXT
  `;

  // `unscheduled` is the default: a task with no window belongs to the side
  // panel, never to the calendar grid.
  yield* sql`
    ALTER TABLE agent_tasks ADD COLUMN scheduling_type TEXT NOT NULL DEFAULT 'unscheduled'
  `;

  // The calendar reads one date range at a time, so the window needs its own
  // index alongside the project index migration 139 already added.
  yield* sql`
    CREATE INDEX IF NOT EXISTS idx_agent_tasks_window
    ON agent_tasks(project_id, scheduled_start, scheduled_end)
    WHERE scheduled_start IS NOT NULL
  `;
});
