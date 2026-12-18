import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Path from "effect/Path";

/** The first line of a cache directory tag (https://bford.info/cachedir/). */
const CACHEDIR_SIGNATURE = "Signature: 8a477f597d28d172789f06886806bc55";

/** Folders never searched: git's own data, and installed packages, which a build reuses. */
const SKIPPED = new Set([".git", "node_modules"]);

/**
 * Removes the build caches a checkout holds: folders tagged with a `CACHEDIR.TAG`, such as cargo's
 * `target`, at its top level or one folder down (`rust/target`). They only hold output a build
 * writes again, and a worktree that moves from task to task keeps every earlier task's output in
 * them. Symbolic links are never followed. Returns the folders removed.
 */
export const clearCacheDirectories = Effect.fn("clearCacheDirectories")(function* (root: string) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const removed: string[] = [];
  const isDirectory = (target: string) =>
    fs.lstat(target).pipe(
      Effect.map((info) => info.type === "Directory"),
      Effect.orElseSucceed(() => false),
    );
  const isCache = (directory: string) =>
    fs.readFileString(path.join(directory, "CACHEDIR.TAG")).pipe(
      Effect.map((text) => text.startsWith(CACHEDIR_SIGNATURE)),
      Effect.orElseSucceed(() => false),
    );
  const visit: (directory: string, depth: number) => Effect.Effect<void> = Effect.fn(
    "clearCacheDirectories.visit",
  )(function* (directory: string, depth: number) {
    const names = yield* fs.readDirectory(directory).pipe(Effect.orElseSucceed(() => []));
    for (const name of names) {
      if (SKIPPED.has(name)) continue;
      const child = path.join(directory, name);
      if (!(yield* isDirectory(child))) continue;
      if (yield* isCache(child)) {
        const gone = yield* fs.remove(child, { recursive: true }).pipe(
          Effect.as(true),
          Effect.catch((error) =>
            Effect.logWarning("could not remove a build cache", { path: child, error }).pipe(
              Effect.as(false),
            ),
          ),
        );
        if (gone) removed.push(child);
      } else if (depth < 1) {
        yield* visit(child, depth + 1);
      }
    }
  });
  yield* visit(root, 0);
  return removed;
});
