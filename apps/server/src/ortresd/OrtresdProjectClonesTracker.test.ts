import { assert, it } from "@effect/vitest";
import {
  OrchestrationDispatchCommandError,
  type ProjectCloneSnapshot,
  type ProjectCloneStartInput,
  ProjectId,
  SourceControlProviderKind,
  SourceControlRepositoryError,
} from "@ortres/contracts";
import * as Cause from "effect/Cause";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Fiber from "effect/Fiber";
import * as Layer from "effect/Layer";
import * as Queue from "effect/Queue";
import * as Redacted from "effect/Redacted";
import * as Stream from "effect/Stream";
import { TestClock } from "effect/testing";
import { type Rpc, type RpcGroup, RpcTest } from "effect/rpc";
import { RpcClientDefect, RpcClientError } from "effect/rpc/RpcClientError";

import * as ProjectCloneTracker from "../project/ProjectCloneTracker.ts";
import * as SourceControlRepositoryService from "../sourceControl/SourceControlRepositoryService.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";
import * as OrtresdInternalTestkit from "./OrtresdInternalTestkit.ts";
import * as OrtresdProjectClones from "./OrtresdProjectClones.ts";
import type { OrtresdProjectClonesRpcs } from "./OrtresdProjectClonesRpcs.ts";

const projectId = ProjectId.make("p1");
const remoteUrl = "https://octocat:s3cret@example.test/a.git";
const input: ProjectCloneStartInput = {
  projectId,
  title: "Repo",
  createdAt: "2026-12-01T00:00:00.000Z",
  remoteUrl,
  destinationPath: "~/repo",
};
const prepared = {
  destinationPath: "/work/repo",
  remoteUrl: "https://example.test/a.git",
  cloneUrl: remoteUrl,
  repository: null,
};
const started = {
  projectId,
  cwd: prepared.destinationPath,
  remoteUrl: prepared.remoteUrl,
  repository: null,
};
const running: ProjectCloneSnapshot = {
  projectId,
  remoteUrl: prepared.remoteUrl,
  destinationPath: prepared.destinationPath,
  repository: null,
  phase: "running",
  stage: "receiving",
  percent: 10,
  detail: null,
  stalled: false,
  error: null,
  startedAt: "2026-12-01T00:00:00.000Z",
  endedAt: null,
  sequence: 1,
};
const hooks: ProjectCloneTracker.ProjectCloneHooks = {
  createProject: () => Effect.void,
  onCloned: () => Effect.void,
};
const lost = new RpcClientError({
  reason: new RpcClientDefect({ message: "socket closed", cause: "closed" }),
});

type Call = Effect.Effect<void, SourceControlRepositoryError | OrchestrationDispatchCommandError>;
type Rpcs = RpcGroup.Rpcs<typeof OrtresdProjectClonesRpcs>;
type Handlers = { readonly [R in Rpcs as R["_tag"]]: Rpc.ToHandlerFn<R, never> };

/** The tracker over a fake ortresd, some of whose calls `connection` may replace. */
const harness = (
  handlers: Partial<Handlers> = {},
  connection: Partial<Record<Rpcs["_tag"], () => Effect.Effect<null, RpcClientError>>> = {},
) => {
  const git: Array<string> = [];
  const repositories = Layer.mock(SourceControlRepositoryService.SourceControlRepositoryService)({
    prepareClone: (request) =>
      Effect.sync(() => {
        git.push(`prepare ${request.destinationPath}`);
        return prepared;
      }),
    cloneRepository: () => Effect.sync(() => git.push("clone")).pipe(Effect.andThen(Effect.never)),
    discardClone: () => Effect.sync(() => git.push("discard")).pipe(Effect.asVoid),
  });
  const ortresd = Layer.effect(
    OrtresdInternal.OrtresdInternal,
    RpcTest.makeClient(OrtresdInternal.OrtresdInternalRpcs, { disableFatalDefects: true }).pipe(
      Effect.map(
        (client) => ({ ...client, ...connection }) as OrtresdInternal.OrtresdInternal["Service"],
      ),
    ),
  ).pipe(
    Layer.provide(
      OrtresdInternal.OrtresdInternalRpcs.toLayer({
        ...OrtresdInternalTestkit.tableDeferrals,
        ...OrtresdInternalTestkit.vcsDeferrals,
        ...handlers,
      }),
    ),
  );
  const layer = OrtresdProjectClones.layerTrackerProxy.pipe(
    Layer.provide(ortresd),
    Layer.provide(repositories),
  );
  return { git, layer };
};

it.effect("asks ortresd for everything it does", () => {
  const asked: Array<unknown> = [];
  const answer =
    <A>(name: string, value: A) =>
    (payload: unknown) =>
      Effect.sync(() => {
        asked.push([name, payload]);
        return value;
      });
  const { git, layer } = harness({
    "internal.projectClones.get": answer("get", running),
    "internal.projectClones.start": answer("start", started),
    "internal.projectClones.cancel": answer("cancel", true),
    "internal.projectClones.retry": answer("retry", false),
    "internal.projectClones.discard": answer("discard", null),
    "internal.projectClones.subscribe": () => Stream.make([], [running]),
  });
  return Effect.gen(function* () {
    const tracker = yield* ProjectCloneTracker.ProjectCloneTracker;
    assert.deepStrictEqual(yield* tracker.get(projectId), running);
    assert.isTrue(yield* tracker.cancel(projectId));
    assert.isFalse(yield* tracker.retry(projectId));
    yield* tracker.discard(projectId);
    assert.deepStrictEqual(yield* Stream.runCollect(tracker.stream), [[], [running]]);
    assert.deepStrictEqual(
      asked,
      ["get", "cancel", "retry", "discard"].map((name) => [name, { projectId }]),
    );
    assert.deepStrictEqual(git, []);
  }).pipe(Effect.provide(layer));
});

it.effect("starts there the clone it prepared here, with its URL in one hidden field", () => {
  let asked: Parameters<Handlers["internal.projectClones.start"]>[0] | undefined;
  const { git, layer } = harness({
    "internal.projectClones.get": () => Effect.succeed(null),
    "internal.projectClones.start": (payload) =>
      Effect.sync(() => {
        asked = payload;
        return started;
      }),
  });
  return Effect.gen(function* () {
    const tracker = yield* ProjectCloneTracker.ProjectCloneTracker;
    assert.deepStrictEqual(yield* tracker.start(input, hooks), started);
    assert.deepStrictEqual(git, ["prepare ~/repo"]);
    const { remoteUrl: _, ...request } = input;
    assert.deepStrictEqual(asked?.input, request);
    assert.strictEqual(Redacted.value(asked!.prepared.cloneUrl), remoteUrl);
    assert.notInclude(JSON.stringify(asked), "s3cret");
  }).pipe(Effect.provide(layer));
});

it.effect("gives the client ortresd's own refusal of a start or a retry", () => {
  const refusal = new SourceControlRepositoryError({
    operation: "cloneRepository",
    provider: SourceControlProviderKind.make("unknown"),
    detail: "This repository is already being cloned.",
  });
  const { layer } = harness({
    "internal.projectClones.get": () => Effect.succeed(null),
    "internal.projectClones.start": () => Effect.fail(refusal),
    "internal.projectClones.retry": () => Effect.fail(refusal),
  });
  return Effect.gen(function* () {
    const tracker = yield* ProjectCloneTracker.ProjectCloneTracker;
    const refusals: ReadonlyArray<Call> = [
      Effect.asVoid(tracker.start(input, hooks)),
      Effect.asVoid(tracker.retry(projectId)),
    ];
    for (const refused of refusals) {
      const error = yield* Effect.flip(refused);
      assert.strictEqual(error._tag, "SourceControlRepositoryError");
      assert.strictEqual(error.message, refusal.message);
    }
  }).pipe(Effect.provide(layer));
});

it.effect("keeps the clones here when ortresd leaves them to this server", () => {
  const { git, layer } = harness();
  return Effect.gen(function* () {
    const tracker = yield* ProjectCloneTracker.ProjectCloneTracker;
    assert.isNull(yield* tracker.get(projectId));
    assert.deepStrictEqual(yield* tracker.start(input, hooks), started);
    assert.strictEqual((yield* tracker.get(projectId))?.phase, "running");
    const [clones] = yield* tracker.stream.pipe(Stream.take(1), Stream.runCollect);
    assert.deepStrictEqual(
      clones?.map((clone) => clone.projectId),
      [projectId],
    );
    assert.isTrue(yield* tracker.cancel(projectId));
    assert.isTrue(yield* tracker.retry(projectId));
    yield* tracker.discard(projectId);
    assert.isNull(yield* tracker.get(projectId));
    assert.strictEqual(git.filter((call) => call.startsWith("prepare")).length, 1);
  }).pipe(Effect.provide(layer));
});

it.effect("refuses a thread, and starts no clone, while ortresd does not answer", () => {
  const { git, layer } = harness(
    {},
    {
      "internal.projectClones.get": () => Effect.fail(lost),
    },
  );
  return Effect.gen(function* () {
    const tracker = yield* ProjectCloneTracker.ProjectCloneTracker;
    const refused = yield* ProjectCloneTracker.rejectCommandsDuringClone(tracker, {
      type: "thread.create",
      projectId,
    }).pipe(Effect.flip);
    assert.strictEqual(
      refused.message,
      "Could not check whether the repository is still being cloned. Try again.",
    );
    const start = yield* Effect.flip(tracker.start(input, hooks));
    assert.instanceOf(start, OrchestrationDispatchCommandError);
    assert.deepStrictEqual(git, []);
  }).pipe(Effect.provide(layer));
});

it.effect("never takes a lost connection for a clone that did not run", () => {
  const unanswered = () => Effect.fail(lost);
  const { git, layer } = harness(
    { "internal.projectClones.get": () => Effect.succeed(null) },
    {
      "internal.projectClones.start": unanswered,
      "internal.projectClones.cancel": unanswered,
      "internal.projectClones.retry": unanswered,
    },
  );
  return Effect.gen(function* () {
    const tracker = yield* ProjectCloneTracker.ProjectCloneTracker;
    const start = yield* Effect.flip(tracker.start(input, hooks));
    assert.strictEqual(
      start.message,
      "Could not confirm that the clone started. Check the project before trying again.",
    );
    assert.deepStrictEqual(git, ["prepare ~/repo"]);
    assert.isTrue(Exit.hasDies(yield* Effect.exit(tracker.cancel(projectId))));
    assert.isTrue(Exit.hasDies(yield* Effect.exit(tracker.retry(projectId))));
  }).pipe(Effect.provide(layer));
});

it.effect("keeps asking ortresd to stop a deleted project's clone", () =>
  Effect.gen(function* () {
    const asked = yield* Queue.unbounded<number>();
    const stopped = yield* Deferred.make<void>();
    let attempts = 0;
    const { git, layer } = harness(
      {},
      {
        "internal.projectClones.discard": () =>
          Effect.suspend(() => {
            Queue.offerUnsafe(asked, ++attempts);
            return attempts < 4
              ? Effect.fail(lost)
              : Effect.as(Deferred.succeed(stopped, undefined), null);
          }),
      },
    );
    yield* Effect.gen(function* () {
      const tracker = yield* ProjectCloneTracker.ProjectCloneTracker;
      // As a delete runs it. It ends although nobody has answered yet.
      yield* Effect.uninterruptible(tracker.discard(projectId));
      assert.isFalse(yield* Deferred.isDone(stopped));
      assert.deepStrictEqual(yield* Queue.takeN(asked, 2), [1, 2]);
      yield* TestClock.adjust("2 seconds");
      yield* Deferred.await(stopped);
      yield* TestClock.adjust("10 seconds");
      assert.strictEqual(attempts, 4);
      assert.deepStrictEqual(git, []);
    }).pipe(Effect.provide(layer));
  }),
);

it.effect("stops asking when this server stops", () =>
  Effect.gen(function* () {
    const { layer } = harness(
      {},
      {
        "internal.projectClones.discard": () => Effect.fail(lost),
      },
    );
    const run = yield* ProjectCloneTracker.ProjectCloneTracker.pipe(
      Effect.flatMap((tracker) => Effect.uninterruptible(tracker.discard(projectId))),
      Effect.provide(layer),
      Effect.forkChild,
    );
    assert.isTrue(Exit.isSuccess(yield* Fiber.await(run)));
  }),
);

it.effect("passes on ortresd's other defects instead of cloning here", () => {
  const dies = () => Effect.die("Invalid payload");
  const { git, layer } = harness({
    "internal.projectClones.get": dies,
    "internal.projectClones.discard": dies,
    "internal.projectClones.subscribe": () => Stream.die("Invalid payload"),
  });
  return Effect.gen(function* () {
    const tracker = yield* ProjectCloneTracker.ProjectCloneTracker;
    const calls: ReadonlyArray<Call> = [
      Effect.asVoid(tracker.get(projectId)),
      Effect.asVoid(tracker.start(input, hooks)),
      tracker.discard(projectId),
      Stream.runDrain(tracker.stream),
    ];
    for (const failing of calls) {
      const exit = yield* Effect.exit(failing);
      assert.isTrue(Exit.isFailure(exit) && Cause.hasDies(exit.cause));
    }
    assert.deepStrictEqual(git, []);
  }).pipe(Effect.provide(layer));
});
