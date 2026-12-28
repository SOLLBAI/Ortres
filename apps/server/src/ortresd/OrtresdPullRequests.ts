import * as Effect from "effect/Effect";
import * as Schema from "effect/Schema";
import { PullRequestRef } from "@ortres/contracts";

import * as PullRequestService from "../pullRequest/PullRequestService.ts";

const decodeReference = Schema.decodeUnknownEffect(PullRequestRef);
const decodeWritten = Schema.decodeUnknownEffect(
  Schema.Struct({ ...PullRequestRef.fields, succeeded: Schema.Boolean }),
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
 * the writes made here make old, and its writes make the reads held here old.
 */
export const makeHandlers = Effect.gen(function* () {
  const pullRequests = yield* PullRequestService.PullRequestService;
  return {
    pullRequestEpochs: (payload: unknown) =>
      decodeReference(payload).pipe(Effect.flatMap(pullRequests.readEpochs), Effect.orDie),
    pullRequestWritten: (payload: unknown) =>
      decodeWritten(payload).pipe(
        Effect.flatMap(({ succeeded, ...reference }) =>
          pullRequests.noteExternalWrite(reference, succeeded),
        ),
        Effect.orDie,
      ),
    pullRequestActed: (payload: unknown) =>
      decodeActed(payload).pipe(
        Effect.flatMap(({ succeeded, stack, mergedAt, ...reference }) =>
          pullRequests.noteExternalAction(reference, { succeeded, stack, mergedAt }),
        ),
        Effect.orDie,
      ),
  };
});
