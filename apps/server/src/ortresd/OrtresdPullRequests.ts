import * as Effect from "effect/Effect";
import * as Schema from "effect/Schema";
import { PullRequestRef, PullRequestSummary } from "@ortres/contracts";

import * as PullRequestService from "../pullRequest/PullRequestService.ts";

const decodeReference = Schema.decodeUnknownEffect(PullRequestRef);
const decodeWritten = Schema.decodeUnknownEffect(
  Schema.Struct({ ...PullRequestRef.fields, succeeded: Schema.Boolean }),
);
const decodeListed = Schema.decodeUnknownEffect(
  Schema.Struct({ refs: Schema.Array(PullRequestRef) }),
);
const decodeDetailRead = Schema.decodeUnknownEffect(
  Schema.Struct({ reference: PullRequestRef, summary: PullRequestSummary }),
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
  };
});
