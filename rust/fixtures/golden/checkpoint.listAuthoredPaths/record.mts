// Runs Node's real listAuthoredPaths on the scenario repos built by the Rust recording helper.
import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
// ORTRES_SRC: a checkout's apps/server/src as a file URL (with a trailing slash).
const src = process.env.ORTRES_SRC;
const ServerConfig = await import(src + "config.ts");
const GitVcsDriver = await import(src + "vcs/GitVcsDriver.ts");
const VcsProcess = await import(src + "vcs/VcsProcess.ts");
const root = process.argv[2];
const names = process.argv.slice(3);
const layer = Layer.mergeAll(GitVcsDriver.layerVcs, GitVcsDriver.layer).pipe(
  Layer.provide(ServerConfig.layerTest(process.cwd(), { prefix: "t3-authored-rec-" })),
  Layer.provideMerge(VcsProcess.layer),
  Layer.provideMerge(Layer.mergeAll(NodeServices.layer, NodeCrypto.layer)),
);
const program = Effect.gen(function* () {
  const driver = yield* GitVcsDriver.makeVcsDriverShape();
  for (const name of names) {
    const cwd = `${root}/${name}/work`;
    const refs = {
      cwd,
      fromCheckpointRef: "refs/t3/checkpoints/authored/from",
      toCheckpointRef: "refs/t3/checkpoints/authored/to",
    };
    const result = yield* driver.checkpoints.listAuthoredPaths(refs).pipe(Effect.result);
    const value = result._tag === "Success" ? (result.success === null ? null : [...result.success].sort()) : `FAIL ${result.failure._tag}`;
    console.log(JSON.stringify({ name, authored: value }));
    if (name === "imported") console.log(JSON.stringify(yield* driver.checkpoints.diffCheckpoints({ ...refs, ignoreWhitespace: true, fallbackFromToHead: false, filePaths: ["mine.txt", "wip.txt"], maxOutputBytes: 10_000_001 })));
  }
});
await Effect.runPromise(program.pipe(Effect.scoped, Effect.provide(layer)));
