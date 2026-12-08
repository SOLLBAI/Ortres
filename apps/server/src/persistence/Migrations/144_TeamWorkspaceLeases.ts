import * as Effect from "effect/Effect";
import * as SqlClient from "effect/sql/SqlClient";

export default Effect.gen(function* () {
  const sql = yield* SqlClient.SqlClient;

  // One lease per group request. Only its holder may dispatch or settle the request, so two
  // clients showing the same team cannot run the same turn twice.
  yield* sql`
    CREATE TABLE IF NOT EXISTS agent_team_request_claims (
      project_id TEXT NOT NULL,
      request_id TEXT NOT NULL,
      owner_id TEXT NOT NULL,
      lease_expires_at INTEGER NOT NULL,
      settled_at INTEGER,
      PRIMARY KEY (project_id, request_id)
    )
  `;

  yield* sql`
    CREATE INDEX IF NOT EXISTS agent_team_request_claims_expiry
    ON agent_team_request_claims (lease_expires_at)
  `;
});
