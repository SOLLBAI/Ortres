import * as Effect from "effect/Effect";
import * as SqlClient from "effect/sql/SqlClient";

/** Subagent threads created before short ids keep their stored id when an adapter resumes them. */
export const readLegacySubagentThreadIds = Effect.gen(function* () {
  const sql = yield* SqlClient.SqlClient;
  const rows = yield* sql<{ readonly threadId: string }>`
    SELECT thread_id AS "threadId" FROM orchestration_v2_projection_threads
    WHERE thread_id LIKE 'thread:provider:%'
  `.pipe(
    Effect.catch((cause) =>
      Effect.logWarning("orchestration-v2.legacy-subagent-thread-ids-unavailable", {
        cause,
      }).pipe(Effect.as([])),
    ),
  );
  return rows.map((row) => row.threadId);
});
