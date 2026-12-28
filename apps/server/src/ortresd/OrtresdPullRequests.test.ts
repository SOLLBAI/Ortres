import { assert, it } from "@effect/vitest";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Layer from "effect/Layer";

import * as PullRequestService from "../pullRequest/PullRequestService.ts";
import * as OrtresdPullRequests from "./OrtresdPullRequests.ts";

it.effect("hands the writes and actions of ortresd to the service that holds the reads", () => {
  const noted: Array<unknown> = [];
  const note = (...args: ReadonlyArray<unknown>) => Effect.sync(() => void noted.push(args));
  return Effect.gen(function* () {
    const handlers = yield* OrtresdPullRequests.makeHandlers;
    const reference = {
      projectId: "p1",
      host: "github.com",
      repository: "acme/web",
      number: 7,
    };
    yield* handlers.pullRequestWritten({ ...reference, succeeded: true });
    yield* handlers.pullRequestActed({ ...reference, succeeded: false, stack: true });
    yield* handlers.pullRequestActed({
      ...reference,
      succeeded: true,
      stack: false,
      mergedAt: "2026-03-03T10:00:00Z",
    });
    assert.deepStrictEqual(noted, [
      [reference, true],
      [reference, { succeeded: false, stack: true, mergedAt: undefined }],
      [reference, { succeeded: true, stack: false, mergedAt: "2026-03-03T10:00:00Z" }],
    ]);
    assert.isTrue(Exit.isFailure(yield* Effect.exit(handlers.pullRequestActed(reference))));
  }).pipe(
    Effect.provide(
      Layer.mock(PullRequestService.PullRequestService)({
        noteExternalWrite: note,
        noteExternalAction: note,
      }),
    ),
  );
});
