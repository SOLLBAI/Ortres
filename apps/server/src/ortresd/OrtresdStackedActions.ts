import { GitManagerServiceError, ProjectId, ThreadId } from "@ortres/contracts";
import * as Effect from "effect/Effect";
import * as Schema from "effect/Schema";

import * as GitManager from "../git/GitManager.ts";

const asker = {
  cwd: Schema.String,
  threadId: Schema.optionalKey(ThreadId),
  projectId: Schema.optionalKey(ProjectId),
};
const decodePullRequest = Schema.decodeUnknownEffect(
  Schema.Struct({
    ...asker,
    baseBranch: Schema.String,
    baseRef: Schema.String,
    headBranch: Schema.String,
  }),
);
const decodeCommit = Schema.decodeUnknownEffect(
  Schema.Struct({
    ...asker,
    branch: Schema.NullOr(Schema.String),
    includeBranch: Schema.Boolean,
    stagedSummary: Schema.String,
    stagedPatch: Schema.String,
  }),
);
const encodeError = Schema.encodeEffect(GitManagerServiceError);

/** A failure is an answer, encoded: ortresd ends its action with that error. */
const answered = <A>(text: Effect.Effect<A, GitManagerServiceError>) =>
  text.pipe(
    Effect.map((value) => ({ value })),
    Effect.catch((failure) =>
      encodeError(failure).pipe(
        Effect.orDie,
        Effect.map((error) => ({ error, message: failure.message })),
      ),
    ),
  );

/** The texts a model writes for a stacked action that ortresd runs. */
export const makeHandlers = Effect.gen(function* () {
  const git = yield* GitManager.GitManager;
  return {
    stackedActionPullRequestText: Effect.fn("OrtresdStackedActions.stackedActionPullRequestText")(
      function* (payload: unknown) {
        const input = yield* decodePullRequest(payload).pipe(Effect.orDie);
        return yield* answered(
          git.writePullRequest(input).pipe(Effect.map(({ title, body }) => ({ title, body }))),
        );
      },
    ),
    stackedActionCommitText: Effect.fn("OrtresdStackedActions.stackedActionCommitText")(function* (
      payload: unknown,
    ) {
      const input = yield* decodeCommit(payload).pipe(Effect.orDie);
      return yield* answered(git.writeCommitMessage(input));
    }),
  };
});
