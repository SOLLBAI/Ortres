import { assert, it } from "@effect/vitest";
import * as NodeServices from "@effect/platform-node/NodeServices";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Path from "effect/Path";

import { clearCacheDirectories } from "./clearCacheDirectories.ts";

const TAG = "Signature: 8a477f597d28d172789f06886806bc55\n# cargo\n";

it.layer(NodeServices.layer)("clearCacheDirectories", (it) => {
  it.effect("removes tagged caches at the top and one folder down, and nothing else", () =>
    Effect.gen(function* () {
      const fs = yield* FileSystem.FileSystem;
      const path = yield* Path.Path;
      const root = yield* fs.makeTempDirectoryScoped({ prefix: "ortres-caches-" });
      const write = (relative: string, contents: string) =>
        fs
          .makeDirectory(path.dirname(path.join(root, relative)), { recursive: true })
          .pipe(Effect.andThen(fs.writeFileString(path.join(root, relative), contents)));
      yield* write("target/CACHEDIR.TAG", TAG);
      yield* write("target/debug/app.exe", "binary");
      yield* write("rust/target/CACHEDIR.TAG", TAG);
      yield* write("rust/target/debug/deps/lib.rlib", "lib");
      yield* write("rust/src/main.rs", "fn main() {}");
      // A tag without the signature is not a cache.
      yield* write("notes/CACHEDIR.TAG", "just a note");
      // Two folders down, inside node_modules, and in .git are out of reach.
      yield* write("a/b/target/CACHEDIR.TAG", TAG);
      yield* write("node_modules/pkg/CACHEDIR.TAG", TAG);
      yield* write(".git/cache/CACHEDIR.TAG", TAG);

      const removed = yield* clearCacheDirectories(root);

      assert.deepEqual(
        removed.map((entry) => path.relative(root, entry).replaceAll("\\", "/")).sort(),
        ["rust/target", "target"],
      );
      for (const gone of ["target", "rust/target"]) {
        assert.isFalse(yield* fs.exists(path.join(root, gone)));
      }
      for (const kept of [
        "rust/src/main.rs",
        "notes/CACHEDIR.TAG",
        "a/b/target/CACHEDIR.TAG",
        "node_modules/pkg/CACHEDIR.TAG",
        ".git/cache/CACHEDIR.TAG",
      ]) {
        assert.isTrue(yield* fs.exists(path.join(root, kept)), kept);
      }
    }).pipe(Effect.scoped),
  );

  it.effect("finds nothing in a folder without caches, or one that is gone", () =>
    Effect.gen(function* () {
      const fs = yield* FileSystem.FileSystem;
      const root = yield* fs.makeTempDirectoryScoped({ prefix: "ortres-caches-" });
      assert.deepEqual(yield* clearCacheDirectories(root), []);
      assert.deepEqual(yield* clearCacheDirectories(`${root}-missing`), []);
    }).pipe(Effect.scoped),
  );
});
