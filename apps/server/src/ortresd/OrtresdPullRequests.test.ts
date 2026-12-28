import { assert, it } from "@effect/vitest";
import type { PullRequestInvalidateInput, ThreadPullRequestKey } from "@ortres/contracts";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Layer from "effect/Layer";
import * as Queue from "effect/Queue";
import * as Stream from "effect/Stream";
import * as SubscriptionRef from "effect/SubscriptionRef";
import * as TestClock from "effect/testing/TestClock";

import * as PullRequestService from "../pullRequest/PullRequestService.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";
import * as OrtresdPullRequests from "./OrtresdPullRequests.ts";

interface Refreshed {
  readonly readers: string;
  readonly revision: number;
}

/** The handlers over a service that records, beside an ortresd that fails while `down`. */
const setup = Effect.gen(function* () {
  const revisions = yield* SubscriptionRef.make(0);
  const linkedRevisions = yield* SubscriptionRef.make(0);
  const refreshed = yield* Queue.unbounded<Refreshed>();
  const refused = yield* Queue.unbounded<Refreshed>();
  const invalidated: Array<readonly [PullRequestInvalidateInput, unknown]> = [];
  const changed: Array<ThreadPullRequestKey> = [];
  const written: Array<unknown> = [];
  const note = (...args: ReadonlyArray<unknown>) => Effect.sync(() => void written.push(args));
  const state = { down: false };
  const ortresd = {
    "internal.pullRequests.refreshed": (payload: Refreshed) =>
      Effect.suspend(() =>
        state.down
          ? Queue.offer(refused, payload).pipe(Effect.andThen(Effect.fail("down")))
          : Queue.offer(refreshed, payload).pipe(Effect.as(null)),
      ),
  } as unknown as OrtresdInternal.OrtresdInternal["Service"];
  const raised = (ref: SubscriptionRef.SubscriptionRef<number>) =>
    SubscriptionRef.changes(ref).pipe(Stream.filter((revision) => revision > 0));
  const handlers = yield* OrtresdPullRequests.makeHandlers.pipe(
    Effect.provide(
      Layer.mergeAll(
        Layer.succeed(OrtresdInternal.OrtresdInternal, ortresd),
        Layer.mock(PullRequestService.PullRequestService)({
          subscribeRefreshes: raised(revisions),
          subscribeLinkedThreadRefreshes: raised(linkedRevisions),
          invalidate: (input, options) =>
            Effect.sync(() => void invalidated.push([input, options])),
          noteExternalWrite: note,
          noteExternalAction: note,
          noteExternalStateChange: (key) => Effect.sync(() => void changed.push(key)),
        }),
      ),
    ),
  );
  return {
    handlers,
    state,
    revisions,
    linkedRevisions,
    refreshed,
    refused,
    invalidated,
    changed,
    written,
  };
});

it.effect("passes every revision on, whichever readers it is for", () =>
  Effect.gen(function* () {
    const { revisions, linkedRevisions, refreshed } = yield* setup;
    yield* SubscriptionRef.set(revisions, 4);
    assert.deepStrictEqual(yield* Queue.take(refreshed), { readers: "pullRequests", revision: 4 });
    yield* SubscriptionRef.set(linkedRevisions, 1);
    assert.deepStrictEqual(yield* Queue.take(refreshed), { readers: "linkedThreads", revision: 1 });
  }).pipe(Effect.scoped),
);

it.effect("passes a revision on once ortresd answers again", () =>
  Effect.gen(function* () {
    const { state, revisions, refreshed, refused } = yield* setup;
    state.down = true;
    yield* SubscriptionRef.set(revisions, 4);
    yield* Queue.take(refused);
    state.down = false;
    yield* TestClock.adjust("1 second");
    assert.deepStrictEqual(yield* Queue.take(refreshed), { readers: "pullRequests", revision: 4 });
  }).pipe(Effect.scoped),
);

it.effect("forgets and syncs what ortresd says is old", () =>
  Effect.gen(function* () {
    const { handlers, invalidated, changed } = yield* setup;
    const reference = { projectId: "p1", repository: "acme/web", number: 7 };
    yield* handlers.pullRequestsInvalidated({ reference });
    yield* handlers.pullRequestsInvalidated({});
    assert.deepStrictEqual(invalidated as ReadonlyArray<unknown>, [
      [{ reference }, { notifyReaders: true }],
      [{}, { notifyReaders: true }],
    ]);
    const key = { host: "github.com", repository: "acme/web", number: 7 };
    yield* handlers.pullRequestStateChanged(key);
    assert.deepStrictEqual(changed, [key]);
  }).pipe(Effect.scoped),
);

it.effect("hands the writes and actions of ortresd to the service that holds the reads", () =>
  Effect.gen(function* () {
    const { handlers, written } = yield* setup;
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
    assert.deepStrictEqual(written, [
      [reference, true],
      [reference, { succeeded: false, stack: true, mergedAt: undefined }],
      [reference, { succeeded: true, stack: false, mergedAt: "2026-03-03T10:00:00Z" }],
    ]);
    assert.isTrue(Exit.isFailure(yield* Effect.exit(handlers.pullRequestActed(reference))));
  }).pipe(Effect.scoped),
);
