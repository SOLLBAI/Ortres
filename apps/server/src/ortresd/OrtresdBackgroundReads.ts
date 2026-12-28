import {
  PullRequestActivity,
  PullRequestDetail,
  PullRequestRef,
  PullRequestStack,
  PullRequestSummary,
  PullRequestThreadCommentsInput,
  PullRequestThreadCommentsResult,
} from "@ortres/contracts";
import * as Effect from "effect/Effect";
import * as Schema from "effect/Schema";

import { GitManager } from "../git/GitManager.ts";
import * as PullRequestService from "../pullRequest/PullRequestService.ts";
import * as GitVcsDriver from "../vcs/GitVcsDriver.ts";
import * as VcsProcess from "../vcs/VcsProcess.ts";

const PullRequestRead = Schema.Union([
  Schema.Struct({
    read: Schema.Literals(["watchFingerprint", "detail", "activity", "stack", "batchesReads"]),
    reference: PullRequestRef,
  }),
  Schema.Struct({
    read: Schema.Literal("summary"),
    reference: PullRequestRef,
    recoverTransientFailure: Schema.Boolean,
    bypassCache: Schema.Boolean,
  }),
  Schema.Struct({
    read: Schema.Literal("threadComments"),
    reference: PullRequestThreadCommentsInput,
  }),
]);
const decodeRead = Schema.decodeUnknownEffect(PullRequestRead);
const decodeForget = Schema.decodeUnknownEffect(Schema.Struct({ reference: PullRequestRef }));
const decodeBranch = Schema.decodeUnknownEffect(
  Schema.Struct({
    cwd: Schema.String,
    branch: Schema.String,
    refresh: Schema.Boolean,
    freshGitState: Schema.Boolean,
    confirmTerminal: Schema.Boolean,
  }),
);
const encodeDetail = Schema.encodeEffect(PullRequestDetail);
const encodeActivity = Schema.encodeEffect(PullRequestActivity);
const encodeStack = Schema.encodeEffect(Schema.NullOr(PullRequestStack));
const encodeSummary = Schema.encodeEffect(PullRequestSummary);
const encodeComments = Schema.encodeEffect(PullRequestThreadCommentsResult);

/**
 * The scalar fields of an error and of those below it. The contract's schema keeps only a cause's
 * message, and ortresd's reactors look for its reason and its retry time.
 */
const encodeError = (error: unknown): unknown => {
  if (!(error instanceof Error)) return String(error);
  const fields = Object.entries(error).filter(
    ([, value]) =>
      typeof value === "string" || typeof value === "number" || typeof value === "boolean",
  );
  return {
    ...Object.fromEntries(fields),
    message: error.message,
    ...(error.cause === undefined ? {} : { cause: encodeError(error.cause) }),
  };
};

const answered = <A, E, R>(read: Effect.Effect<A, E, R>) =>
  read.pipe(
    Effect.map((value) => ({ value })),
    Effect.catch((error) => Effect.succeed({ error: encodeError(error) })),
    Effect.provideService(GitVcsDriver.BackgroundGitWork, true),
    Effect.provideService(VcsProcess.Background, true),
  );

/**
 * What ortresd's background services read of this server: the pull requests on hosts ortresd has
 * no client for, and the pull request of a branch, whose lookups and their cache are here.
 */
export const makeHandlers = Effect.gen(function* () {
  const pullRequests = yield* PullRequestService.PullRequestService;
  const git = yield* GitManager;

  const read = (input: typeof PullRequestRead.Type): Effect.Effect<unknown> => {
    switch (input.read) {
      case "watchFingerprint":
        return answered(pullRequests.watchFingerprint(input.reference));
      case "detail":
        return answered(
          pullRequests
            .detail({ ...input.reference, allowStale: false })
            .pipe(Effect.flatMap(encodeDetail)),
        );
      case "activity":
        return answered(
          pullRequests.activity(input.reference).pipe(Effect.flatMap(encodeActivity)),
        );
      case "stack":
        return answered(
          pullRequests
            .stack(input.reference, { includeDetails: false })
            .pipe(Effect.flatMap(encodeStack)),
        );
      case "batchesReads":
        return answered(pullRequests.batchesReads(input.reference));
      case "summary":
        return answered(
          pullRequests
            .summary(input.reference, {
              recoverTransientFailure: input.recoverTransientFailure,
              bypassCache: input.bypassCache,
            })
            .pipe(Effect.flatMap(encodeSummary)),
        );
      case "threadComments":
        return answered(
          pullRequests.threadComments(input.reference).pipe(Effect.flatMap(encodeComments)),
        );
    }
  };

  return {
    orchestrationPullRequestRead: (payload: unknown) =>
      decodeRead(payload).pipe(Effect.orDie, Effect.flatMap(read)),
    orchestrationPullRequestForget: (payload: unknown) =>
      decodeForget(payload).pipe(
        Effect.orDie,
        Effect.flatMap((input) => pullRequests.invalidate(input)),
        Effect.as(null),
      ),
    orchestrationBranchPullRequest: (payload: unknown) =>
      decodeBranch(payload).pipe(
        Effect.orDie,
        Effect.flatMap(({ cwd, branch, ...options }) =>
          answered(git.branchPullRequest({ cwd, branch }, options)),
        ),
      ),
  };
});
