import { assert, it } from "@effect/vitest";
import * as NodeServices from "@effect/platform-node/NodeServices";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Stream from "effect/Stream";
import type { VcsBranchStatus } from "@ortres/contracts";
import { RpcTest } from "effect/rpc";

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
      }),
    ),
  );

const layerProxy = (handlers: BranchHandlers) =>
  VcsStatusBroadcaster.layerOrtresdProxy.pipe(
    Layer.provide(layerOrtresd(handlers)),
    Layer.provide(FileSystem.layerNoop({ realPath: (path) => Effect.succeed(path) })),
    Layer.provideMerge(NodeServices.layer),
    Layer.provide(Layer.mock(BackgroundPolicy.BackgroundPolicy)({})),
    Layer.provide(
      Layer.mock(GitWorkflowService.GitWorkflowService)({
        currentBranch: () => Effect.succeed("local"),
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
