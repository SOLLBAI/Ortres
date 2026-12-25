import * as Effect from "effect/Effect";
import * as Schema from "effect/Schema";

import * as WorkspaceEntries from "../workspace/WorkspaceEntries.ts";

const decodeRequest = Schema.decodeUnknownEffect(Schema.Struct({ cwd: Schema.String }));

/** Refreshes this server's search indexes of a workspace in which ortresd created a file. */
export const makeHandlers = Effect.gen(function* () {
  const workspaceEntries = yield* WorkspaceEntries.WorkspaceEntries;
  return {
    refreshWorkspaceEntries: (payload: unknown) =>
      decodeRequest(payload).pipe(
        Effect.flatMap(({ cwd }) => workspaceEntries.refresh(cwd)),
        Effect.as(null),
        Effect.orDie,
      ),
  };
});
