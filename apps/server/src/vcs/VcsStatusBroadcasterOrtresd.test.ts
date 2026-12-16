import { assert, it } from "@effect/vitest";
import * as NodeServices from "@effect/platform-node/NodeServices";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Stream from "effect/Stream";
import { SourceControlProviderKind } from "@ortres/contracts";
import type { VcsBranchStatus, VcsStatusLocalResult } from "@ortres/contracts";
import { RpcTest } from "effect/rpc";
import * as TestClock from "effect/testing/TestClock";

import * as BackgroundPolicy from "../background/BackgroundPolicy.ts";
import * as GitWorkflowService from "../git/GitWorkflowService.ts";
import * as OrtresdInternal from "../ortresd/OrtresdInternal.ts";
import * as VcsStatusBroadcaster from "./VcsStatusBroadcaster.ts";

const deferral = { _tag: "OrtresdDefer" };

interface BranchHandlers {
  readonly streamBranchStatus: Stream.Stream<VcsBranchStatus>;
  readonly refreshBranchStatus: Effect.Effect<VcsBranchStatus>;
  readonly streamBranchChanges?: Stream.Stream<{
    readonly cwd: string;
    readonly refName: string | null;
  }>;
  readonly readLocalStatus?: (input: {
    readonly cwd: string;
    readonly includeBranchChanges: boolean;
  }) => Effect.Effect<VcsStatusLocalResult>;
}

/** This server's client, connected in memory to a stand-in for ortresd. */
const layerOrtresd = (handlers: BranchHandlers) =>
  Layer.effect(
    OrtresdInternal.OrtresdInternal,
    RpcTest.makeClient(OrtresdInternal.OrtresdInternalRpcs, { disableFatalDefects: true }),
  ).pipe(
    Layer.provide(
      OrtresdInternal.OrtresdInternalRpcs.toLayer({
        "internal.ping": () => Effect.succeed("pong" as const),
        "internal.ticks": () => Stream.empty,
        "internal.vcs.streamBranchStatus": () => handlers.streamBranchStatus,
        "internal.vcs.refreshBranchStatus": () => handlers.refreshBranchStatus,
        "internal.vcs.streamBranchChanges": () => handlers.streamBranchChanges ?? Stream.never,
        "internal.vcs.readLocalStatus": (input) =>
          handlers.readLocalStatus?.(input) ?? Effect.die(deferral),
        "internal.vcs.readRemoteDetails": () => Effect.die(deferral),
        "internal.vcs.readRemoteStatus": () => Effect.die(deferral),
        "internal.vcs.nodeRequests": () => Stream.never,
        "internal.vcs.answer": () => Effect.succeed(null),
      }),
    ),
  );

const localStatus = (refName: string): VcsStatusLocalResult => ({
  isRepo: true,
  sourceControlProvider: {
    kind: SourceControlProviderKind.make("github"),
    name: "GitHub",
    baseUrl: "https://github.com",
  },
  hasPrimaryRemote: true,
  isDefaultRef: false,
  refName,
  hasWorkingTreeChanges: false,
  workingTree: { files: [], insertions: 0, deletions: 0 },
});

const layerProxy = (
  handlers: BranchHandlers,
  checkout = { branch: "local" },
  nodeReads = { count: 0 },
) =>
  VcsStatusBroadcaster.layerOrtresdProxy.pipe(
    Layer.provide(layerOrtresd(handlers)),
    Layer.provide(FileSystem.layerNoop({ realPath: (path) => Effect.succeed(path) })),
    Layer.provideMerge(NodeServices.layer),
    Layer.provide(Layer.mock(BackgroundPolicy.BackgroundPolicy)({})),
    Layer.provide(
      Layer.mock(GitWorkflowService.GitWorkflowService)({
        currentBranch: () => Effect.sync(() => checkout.branch),
        localStatus: () =>
          Effect.sync(() => {
            nodeReads.count += 1;
            return localStatus(checkout.branch);
          }),
        repositoryRoot: (cwd) => Effect.succeed(cwd),
        headPath: () => Effect.succeed(null),
        invalidateLocalStatus: () => Effect.void,
      }),
    ),
  );

it.effect("reads branches from ortresd and follows its changes with this server's", () =>
  Effect.gen(function* () {
    const broadcaster = yield* VcsStatusBroadcaster.VcsStatusBroadcaster;
    const branches = yield* Stream.runCollect(
      broadcaster.streamBranchStatus({ cwd: "/repo" }).pipe(Stream.take(2)),
    );
    assert.deepStrictEqual(Array.from(branches), [
      { refName: "main", isRepo: true },
      { refName: "feature", isRepo: true },
    ]);

    // Detailed status still publishes here, so both sources reach WorktreeBranchSync.
    const local = Deferred.makeUnsafe<{ readonly cwd: string; readonly refName: string | null }>();
    yield* Stream.runForEach(broadcaster.streamBranchChanges, (change) =>
      change.cwd === "/repo"
        ? Effect.asVoid(broadcaster.refreshBranchStatus({ cwd: "/local" }))
        : Effect.asVoid(Deferred.succeed(local, change)),
    ).pipe(Effect.forkScoped);
    assert.deepStrictEqual(yield* Deferred.await(local), { cwd: "/local", refName: "local" });
  }).pipe(
    Effect.provide(
      layerProxy({
        streamBranchStatus: Stream.make(
          { refName: "main", isRepo: true },
          { refName: "feature", isRepo: true },
        ),
        streamBranchChanges: Stream.concat(
          Stream.make({ cwd: "/repo", refName: "feature" }),
          Stream.never,
        ),
        refreshBranchStatus: Effect.die(deferral),
      }),
    ),
  ),
);

it.effect("answers here what ortresd defers or cannot read", () =>
  Effect.gen(function* () {
    const broadcaster = yield* VcsStatusBroadcaster.VcsStatusBroadcaster;
    const local = { refName: "local", isRepo: true };
    const streamed = yield* Stream.runCollect(
      broadcaster.streamBranchStatus({ cwd: "/repo" }).pipe(Stream.take(1)),
    );
    assert.deepStrictEqual(Array.from(streamed), [local]);
    assert.deepStrictEqual(yield* broadcaster.refreshBranchStatus({ cwd: "/repo" }), local);
  }).pipe(
    Effect.provide(
      layerProxy({
        streamBranchStatus: Stream.die(deferral),
        refreshBranchStatus: Effect.die("ortresd went away"),
      }),
    ),
  ),
);

it.effect("refreshes ortresd's branch and this server's detailed status", () => {
  const checkout = { branch: "main" };
  let ortresdRefreshes = 0;
  return Effect.gen(function* () {
    const broadcaster = yield* VcsStatusBroadcaster.VcsStatusBroadcaster;
    const details = yield* Stream.toPull(
      broadcaster.streamStatus({ cwd: "/repo", includeRemote: false }),
    );
    const [snapshot] = yield* details;
    assert.deepStrictEqual(snapshot, {
      _tag: "snapshot",
      local: localStatus("main"),
      remote: null,
    });

    checkout.branch = "next";
    assert.deepStrictEqual(yield* broadcaster.refreshBranchStatus({ cwd: "/repo" }), {
      refName: "next",
      isRepo: true,
    });
    assert.strictEqual(ortresdRefreshes, 1);
    assert.deepStrictEqual(yield* details, [{ _tag: "localUpdated", local: localStatus("next") }]);
  }).pipe(
    Effect.provide(
      layerProxy(
        {
          streamBranchStatus: Stream.never,
          refreshBranchStatus: Effect.sync(() => {
            ortresdRefreshes += 1;
            return { refName: "next", isRepo: true };
          }),
        },
        checkout,
      ),
    ),
  );
});

it.effect("reads local status through ortresd and publishes it from here", () => {
  const checkout = { branch: "main" };
  const nodeReads = { count: 0 };
  const reads: Array<{ readonly cwd: string; readonly includeBranchChanges: boolean }> = [];
  return Effect.gen(function* () {
    const broadcaster = yield* VcsStatusBroadcaster.VcsStatusBroadcaster;
    const details = yield* Stream.toPull(
      broadcaster.streamStatus({ cwd: "/repo", includeRemote: false }),
    );
    assert.deepStrictEqual(yield* details, [
      { _tag: "snapshot", local: localStatus("ortresd-main"), remote: null },
    ]);

    checkout.branch = "next";
    assert.deepStrictEqual(
      yield* broadcaster.refreshLocalStatus("/repo"),
      localStatus("ortresd-next"),
    );
    assert.deepStrictEqual(yield* details, [
      { _tag: "localUpdated", local: localStatus("ortresd-next") },
    ]);
    assert.deepStrictEqual(reads, [
      { cwd: "/repo", includeBranchChanges: false },
      { cwd: "/repo", includeBranchChanges: false },
    ]);
    assert.strictEqual(nodeReads.count, 0);
  }).pipe(
    Effect.provide(
      layerProxy(
        {
          streamBranchStatus: Stream.never,
          refreshBranchStatus: Effect.die(deferral),
          readLocalStatus: (input) =>
            Effect.sync(() => {
              reads.push(input);
              return localStatus(`ortresd-${checkout.branch}`);
            }),
        },
        checkout,
        nodeReads,
      ),
    ),
  );
});

it.effect("reads local status here when ortresd hands it back", () => {
  const nodeReads = { count: 0 };
  return Effect.gen(function* () {
    const broadcaster = yield* VcsStatusBroadcaster.VcsStatusBroadcaster;
    assert.deepStrictEqual(yield* broadcaster.refreshLocalStatus("/repo"), localStatus("local"));
    assert.strictEqual(nodeReads.count, 1);
  }).pipe(
    Effect.provide(
      layerProxy(
        { streamBranchStatus: Stream.never, refreshBranchStatus: Effect.die(deferral) },
        undefined,
        nodeReads,
      ),
    ),
  );
});

it.effect("reads local status here when ortresd never answers", () => {
  const nodeReads = { count: 0 };
  return Effect.gen(function* () {
    const broadcaster = yield* VcsStatusBroadcaster.VcsStatusBroadcaster;
    const read = yield* broadcaster.refreshLocalStatus("/repo").pipe(Effect.forkChild);
    yield* TestClock.adjust("34 seconds");
    assert.isUndefined(read.pollUnsafe());
    yield* TestClock.adjust("1 second");
    assert.deepStrictEqual(yield* Fiber.join(read), localStatus("local"));
    assert.strictEqual(nodeReads.count, 1);
  }).pipe(
    Effect.provide(
      layerProxy(
        {
          streamBranchStatus: Stream.never,
          refreshBranchStatus: Effect.die(deferral),
          readLocalStatus: () => Effect.never,
        },
        undefined,
        nodeReads,
      ),
    ),
  );
});
