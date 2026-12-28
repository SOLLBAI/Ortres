import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Schedule from "effect/Schedule";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";
import {
  PullRequestInvalidateInput,
  PullRequestRef,
  PullRequestSummary,
  ThreadPullRequestKey,
} from "@ortres/contracts";

import * as PullRequestService from "../pullRequest/PullRequestService.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";

const decodeReference = Schema.decodeUnknownEffect(PullRequestRef);
const decodeInvalidate = Schema.decodeUnknownEffect(PullRequestInvalidateInput);
const decodeKey = Schema.decodeUnknownEffect(ThreadPullRequestKey);
const decodeWritten = Schema.decodeUnknownEffect(
  Schema.Struct({ ...PullRequestRef.fields, succeeded: Schema.Boolean }),
);
const decodeListed = Schema.decodeUnknownEffect(
  Schema.Struct({ refs: Schema.Array(PullRequestRef) }),
);
const decodeDetailRead = Schema.decodeUnknownEffect(
  Schema.Struct({ reference: PullRequestRef, summary: PullRequestSummary }),
);

const backoff = Schedule.exponential("1 second").pipe(
  Schedule.modifyDelay(({ duration }) =>
    Effect.succeed(Duration.min(duration, Duration.minutes(1))),
  ),
);

const decodeActed = Schema.decodeUnknownEffect(
  Schema.Struct({
    ...PullRequestRef.fields,
    succeeded: Schema.Boolean,
    stack: Schema.Boolean,
    mergedAt: Schema.optionalKey(Schema.String),
  }),
);

/**
 * What ortresd asks for the pull request methods it answers. It holds reads of its own, which
 * the writes made here make old, and its writes make the reads held here old. Clients follow
 * the revisions in ortresd, so each one raised here, for a write of either side, is passed on.
 */
export const makeHandlers = Effect.gen(function* () {
  const pullRequests = yield* PullRequestService.PullRequestService;
  const ortresd = yield* OrtresdInternal.OrtresdInternal;

  const passOn = (readers: "pullRequests" | "linkedThreads", revisions: Stream.Stream<number>) =>
    revisions.pipe(
      Stream.runForEach((revision) =>
        Effect.suspend(() =>
          ortresd["internal.pullRequests.refreshed"]({ readers, revision }),
        ).pipe(
          Effect.tapCause((cause) =>
            Effect.logWarning("ortresd did not take a pull request revision; retrying", { cause }),
          ),
          Effect.retry(backoff),
        ),
      ),
      Effect.forkScoped,
    );
  yield* passOn("pullRequests", pullRequests.subscribeRefreshes);
  yield* passOn("linkedThreads", pullRequests.subscribeLinkedThreadRefreshes);

  return {
    pullRequestEpochs: (payload: unknown) =>
      decodeReference(payload).pipe(Effect.flatMap(pullRequests.readEpochs), Effect.orDie),
    pullRequestListingEpochs: (payload: unknown) =>
      decodeListed(payload).pipe(
        Effect.flatMap(({ refs }) => pullRequests.readListingEpochs(refs)),
        Effect.orDie,
      ),
    pullRequestDetailRead: (payload: unknown) =>
      decodeDetailRead(payload).pipe(
        Effect.flatMap(({ reference, summary }) =>
          pullRequests.noteExternalDetail(reference, summary),
        ),
        Effect.orDie,
      ),
    pullRequestWritten: (payload: unknown) =>
      decodeWritten(payload).pipe(
        Effect.flatMap(({ succeeded, ...reference }) =>
          pullRequests.noteExternalWrite(reference, succeeded),
        ),
        Effect.orDie,
      ),
    pullRequestsInvalidated: (payload: unknown) =>
      decodeInvalidate(payload).pipe(
        Effect.flatMap((input) => pullRequests.invalidate(input, { notifyReaders: true })),
        Effect.orDie,
      ),
    pullRequestStateChanged: (payload: unknown) =>
      decodeKey(payload).pipe(Effect.flatMap(pullRequests.noteExternalStateChange), Effect.orDie),
    pullRequestActed: (payload: unknown) =>
      decodeActed(payload).pipe(
        Effect.flatMap(({ succeeded, stack, mergedAt, ...reference }) =>
          pullRequests.noteExternalAction(reference, { succeeded, stack, mergedAt }),
        ),
        Effect.orDie,
      ),
  };
});
