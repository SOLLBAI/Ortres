import { assert, it } from "@effect/vitest";
import * as Cause from "effect/Cause";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Queue from "effect/Queue";
import * as Stream from "effect/Stream";
import { RpcTest } from "effect/rpc";
import * as TestClock from "effect/testing/TestClock";

import { GitManager } from "../git/GitManager.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";
import * as OrtresdNodeRequests from "./OrtresdNodeRequests.ts";

type Subscription = Queue.Queue<OrtresdInternal.NodeRequest, Cause.Done>;
interface Answer {
  readonly id: number;
  readonly exit: OrtresdInternal.NodeAnswerExit;
}

/** A stand-in for ortresd: each subscription is a queue the test feeds, and answers queue up. */
const makeFakeOrtresd = Effect.gen(function* () {
  const subscriptions = yield* Queue.unbounded<Subscription>();
  const answers = yield* Queue.unbounded<Answer>();
  const deferral = { _tag: "OrtresdDefer" };
  const client = yield* RpcTest.makeClient(OrtresdInternal.OrtresdInternalRpcs, {
    disableFatalDefects: true,
  }).pipe(
    Effect.provide(
      OrtresdInternal.OrtresdInternalRpcs.toLayer({
        "internal.ping": () => Effect.succeed("pong" as const),
        "internal.ticks": () => Stream.empty,
        "internal.vcs.streamBranchStatus": () => Stream.never,
        "internal.vcs.refreshBranchStatus": () => Effect.die(deferral),
        "internal.vcs.streamBranchChanges": () => Stream.never,
        "internal.vcs.readLocalStatus": () => Effect.die(deferral),
        "internal.vcs.readRemoteDetails": () => Effect.die(deferral),
        "internal.vcs.readRemoteStatus": () => Effect.die(deferral),
        "internal.vcs.nodeRequests": () =>
          Stream.unwrap(
            Effect.gen(function* () {
              const requests: Subscription = yield* Queue.unbounded<
                OrtresdInternal.NodeRequest,
                Cause.Done
              >();
              yield* Queue.offer(subscriptions, requests);
              return Stream.fromQueue(requests);
            }),
          ),
        "internal.vcs.answer": (answer) => Queue.offer(answers, answer).pipe(Effect.as(null)),
      }),
    ),
  );
  return { client, subscriptions, answers };
});

const serving = (handlers: OrtresdNodeRequests.NodeRequestHandlers) =>
  Effect.gen(function* () {
    const fake = yield* makeFakeOrtresd;
    yield* OrtresdNodeRequests.serve(handlers).pipe(
      Effect.provideService(OrtresdInternal.OrtresdInternal, fake.client),
      Effect.forkScoped,
    );
    return fake;
  });

it.effect("answers each request by id and fails unknown ones", () =>
  Effect.gen(function* () {
    const fake = yield* serving({
      double: (payload) => Effect.succeed(Number(payload) * 2),
      broken: () => Effect.die("no"),
    });
    const requests = yield* Queue.take(fake.subscriptions);
    yield* Queue.offer(requests, { id: 1, tag: "double", payload: 21 });
    assert.deepStrictEqual(yield* Queue.take(fake.answers), {
      id: 1,
      exit: { _tag: "Success", value: 42 },
    });
    for (const [id, tag, text] of [
      [2, "nope", "Unknown request from ortresd: nope"],
      [3, "toString", "Unknown request from ortresd: toString"],
      [4, "broken", "no"],
    ] as const) {
      yield* Queue.offer(requests, { id, tag, payload: null });
      const answer = yield* Queue.take(fake.answers);
      assert.strictEqual(answer.id, id);
      assert.strictEqual(answer.exit._tag, "Failure");
      if (answer.exit._tag === "Failure") assert.include(answer.exit.cause[0]?.defect, text);
    }
  }).pipe(Effect.scoped),
);

it.effect("subscribes again once ortresd ends the stream", () =>
  Effect.gen(function* () {
    const fake = yield* serving({ echo: Effect.succeed });
    yield* Queue.end(yield* Queue.take(fake.subscriptions));
    yield* TestClock.adjust("1 second");
    const requests = yield* Queue.take(fake.subscriptions);
    yield* Queue.offer(requests, { id: 7, tag: "echo", payload: "again" });
    assert.deepStrictEqual(yield* Queue.take(fake.answers), {
      id: 7,
      exit: { _tag: "Success", value: "again" },
    });
  }).pipe(Effect.scoped),
);

it.effect("gives up on a request that does not finish, and runs at most 8 at once", () =>
  Effect.gen(function* () {
    let running = 0;
    const started = yield* Queue.unbounded<number>();
    const fake = yield* serving({
      hang: (payload) =>
        Effect.sync(() => running++).pipe(
          Effect.andThen(Queue.offer(started, Number(payload))),
          Effect.andThen(Effect.never),
          Effect.ensuring(Effect.sync(() => running--)),
        ),
    });
    const requests = yield* Queue.take(fake.subscriptions);
    for (let id = 1; id <= 9; id++) {
      yield* Queue.offer(requests, { id, tag: "hang", payload: id });
    }
    for (let i = 0; i < 8; i++) yield* Queue.take(started);
    assert.strictEqual(running, 8);
    const ninth = yield* Deferred.make<number>();
    yield* Queue.take(started).pipe(
      Effect.flatMap((id) => Deferred.succeed(ninth, id)),
      Effect.forkScoped,
    );
    yield* TestClock.adjust("40 seconds");
    const answer = yield* Queue.take(fake.answers);
    assert.strictEqual(answer.exit._tag, "Failure");
    if (answer.exit._tag === "Failure") {
      assert.include(answer.exit.cause[0]?.defect, "hang did not finish in time");
    }
    // A slot freed, so the ninth request starts.
    assert.strictEqual(yield* Deferred.await(ninth), 9);
  }).pipe(Effect.scoped),
);

it.effect("pullRequestStatus completes ortresd's details through GitManager", () =>
  Effect.gen(function* () {
    const details = {
      isRepo: true,
      hasPrimaryRemote: true,
      defaultBranch: "main",
      isDefaultBranch: false,
      branch: "feature",
      upstreamRef: "origin/feature",
      hasUpstream: true,
      aheadCount: 2,
      behindCount: 1,
      aheadOfDefaultCount: 3,
    };
    const calls: Array<unknown> = [];
    const handlers = yield* OrtresdNodeRequests.makeHandlers.pipe(
      Effect.provide(
        Layer.mock(GitManager)({
          remoteStatus: (input, options) =>
            Effect.sync(() => {
              calls.push({ input, options });
              return {
                hasUpstream: true,
                aheadCount: 2,
                behindCount: 1,
                aheadOfDefaultCount: 0,
                pr: null,
              };
            }),
        }),
      ),
    );
    const answer = yield* handlers.pullRequestStatus({ cwd: "/repo", details });
    assert.deepStrictEqual(answer, {
      hasUpstream: true,
      aheadCount: 2,
      behindCount: 1,
      aheadOfDefaultCount: 0,
      pr: null,
    });
    assert.deepStrictEqual(calls, [
      { input: { cwd: "/repo" }, options: { refreshUpstream: false, statusDetails: details } },
    ]);
    const invalid = yield* Effect.exit(handlers.pullRequestStatus({ cwd: "/repo" }));
    assert.strictEqual(invalid._tag, "Failure");
  }),
);
