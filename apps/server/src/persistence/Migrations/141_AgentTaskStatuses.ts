import * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";
import * as SqlClient from "effect/sql/SqlClient";

/**
 * Removed statuses map to the closest remaining one — backlog to todo and
 * completed to cancelled — with a status update recorded for each.
 */
export default Effect.gen(function* () {
  const sql = yield* SqlClient.SqlClient;
  const nowIso = DateTime.formatIso(yield* DateTime.now);
  const systemActor = JSON.stringify({ type: "system", label: "migration" });

  // Recorded before the rows move, so the update can still see the old status.
  yield* sql`
    INSERT INTO agent_task_updates (update_id, task_id, at, actor_json, kind, message, status, progress)
    SELECT 'task-update:141-backlog:' || task_id, task_id, ${nowIso}, ${systemActor}, 'status',
           'Moved to To do; the backlog status was removed.', 'todo', NULL
    FROM agent_tasks WHERE status = 'backlog'
  `;

  yield* sql`
    INSERT INTO agent_task_updates (update_id, task_id, at, actor_json, kind, message, status, progress)
    SELECT 'task-update:141-completed:' || task_id, task_id, ${nowIso}, ${systemActor}, 'status',
           'Moved to Cancelled; the completed status was removed.', 'cancelled', NULL
    FROM agent_tasks WHERE status = 'completed'
  `;

  yield* sql`
    UPDATE agent_tasks
    SET status = 'todo', updated_at = ${nowIso}, updated_by_json = ${systemActor}
    WHERE status = 'backlog'
  `;

  // A cancelled task is terminal, so it carries a date like every other close.
  yield* sql`
    UPDATE agent_tasks
    SET status = 'cancelled',
        completed_at = COALESCE(completed_at, ${nowIso}),
        updated_at = ${nowIso},
        updated_by_json = ${systemActor}
    WHERE status = 'completed'
  `;
});
