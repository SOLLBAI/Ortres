import { GitManagerServiceError, ProjectId, ThreadId } from "@ortres/contracts";
import * as Effect from "effect/Effect";
import * as Schema from "effect/Schema";

import * as GitManager from "../git/GitManager.ts";

const decodeText = Schema.decodeUnknownEffect(
  Schema.Struct({
    cwd: Schema.String,
    threadId: Schema.optionalKey(ThreadId),
    projectId: Schema.optionalKey(ProjectId),
    baseBranch: Schema.String,
    baseRef: Schema.String,
    headBranch: Schema.String,
  }),
);
const encodeError = Schema.encodeEffect(GitManagerServiceError);

/** What a stacked action that ortresd runs still has this server do before it opens a pull request. */
export const makeHandlers = Effect.gen(function* () {
  const git = yield* GitManager.GitManager;
  return {
    /** A failure is an answer, encoded: ortresd ends its action with that error. */
    stackedActionPullRequestText: Effect.fn("OrtresdStackedActions.stackedActionPullRequestText")(
      function* (payload: unknown) {
        const input = yield* decodeText(payload).pipe(Effect.orDie);
        return yield* git.writePullRequest(input).pipe(
          Effect.map(({ title, body }) => ({ value: { title, body } })),
          Effect.catch((failure) =>
            encodeError(failure).pipe(
              Effect.orDie,
              Effect.map((error) => ({ error, message: failure.message })),
            ),
          ),
        );
      },
    ),
  };
});
