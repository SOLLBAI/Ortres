// Runs Node's real CheckpointDiffQuery.getTurnDiff / getFullThreadDiff, over the real
// CheckpointStore and git, on the tracked-repository scenario the Rust recording helper built.
import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import { readFileSync } from "node:fs";
// ORTRES_SRC: a checkout's apps/server/src as a file URL (with a trailing slash).
const src = process.env.ORTRES_SRC;
const ThreadManagement = await import(src + "orchestration-v2/ThreadManagementService.ts");
const VcsDriverRegistry = await import(src + "vcs/VcsDriverRegistry.ts");
const VcsProcess = await import(src + "vcs/VcsProcess.ts");
const CheckpointStore = await import(src + "checkpointing/CheckpointStore.ts");
const CheckpointDiffQuery = await import(src + "checkpointing/CheckpointDiffQuery.ts");
const { root, projection, requests } = JSON.parse(
  readFileSync(`${process.argv[2]}/projection.json`, "utf8"),
);
const layerVcsProcess = VcsProcess.layer.pipe(Layer.provide(NodeServices.layer));
const layerStore = CheckpointStore.layer.pipe(
  Layer.provide(VcsDriverRegistry.layer.pipe(Layer.provide(layerVcsProcess))),
  Layer.provide(NodeServices.layer),
);
const layer = Layer.merge(layerStore, layerVcsProcess).pipe(
  Layer.provideMerge(NodeServices.layer),
  Layer.provideMerge(NodeCrypto.layer),
);
const escapedRoot = JSON.stringify(root).slice(1, -1);
const program = Effect.gen(function* () {
  const query = yield* CheckpointDiffQuery.make.pipe(
    Effect.provide(
      Layer.mock(ThreadManagement.ThreadManagementService)({
        getCheckpointContext: () => Effect.succeed(projection),
      }),
    ),
  );
  for (const request of requests) {
    const result = request.fullThread
      ? yield* query.getFullThreadDiff({ threadId: "t1", toTurnCount: request.toTurnCount })
      : yield* query.getTurnDiff({
          threadId: "t1",
          fromTurnCount: request.fromTurnCount,
          toTurnCount: request.toTurnCount,
        });
    const text = JSON.stringify(result).split(escapedRoot).join("<root>");
    console.log(JSON.stringify({ name: request.name, result: JSON.parse(text) }));
  }
});
await Effect.runPromise(program.pipe(Effect.scoped, Effect.provide(layer)));
