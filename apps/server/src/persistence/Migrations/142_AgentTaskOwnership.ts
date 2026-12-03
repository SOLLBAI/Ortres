import * as Effect from "effect/Effect";
import * as SqlClient from "effect/sql/SqlClient";

/**
 * A backlog item can be owned by one team, and confirmation marks it done even
 * though the flat status set has no dedicated "waiting" state. A part can ask
 * for a user decision, which rolls up to its parent's read model.
 */
export default Effect.gen(function* () {
  const sql = yield* SqlClient.SqlClient;

  yield* sql`ALTER TABLE agent_tasks ADD COLUMN team_id TEXT`;
  yield* sql`ALTER TABLE agent_tasks ADD COLUMN requires_confirmation INTEGER NOT NULL DEFAULT 0`;
  yield* sql`ALTER TABLE agent_tasks ADD COLUMN confirmed_at TEXT`;
  yield* sql`ALTER TABLE agent_tasks ADD COLUMN needs_user INTEGER NOT NULL DEFAULT 0`;

  // The team Tasks tab reads one team's work; unowned ad-hoc rows stay out.
  yield* sql`
    CREATE INDEX IF NOT EXISTS idx_agent_tasks_team
    ON agent_tasks(project_id, team_id, updated_at DESC)
    WHERE team_id IS NOT NULL
  `;
});
