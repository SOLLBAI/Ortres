import * as Effect from "effect/Effect";
import * as SqlClient from "effect/sql/SqlClient";

export default Effect.gen(function* () {
  const sql = yield* SqlClient.SqlClient;

  // One document per project. The team graph is written whole so a browser
  // never half-updates members, edges and chat while another device reads it.
  yield* sql`
    CREATE TABLE IF NOT EXISTS agent_team_workspaces (
      project_id TEXT PRIMARY KEY,
      state_json TEXT NOT NULL,
      updated_at TEXT NOT NULL
    )
  `;
});
