/** Finds the `ortresd` program that development tools start, which nothing here builds. */

import * as HostProcess from "@ortres/shared/HostProcess";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Path from "effect/Path";
import * as Schema from "effect/Schema";

export const ORTRESD_PATH_VARIABLE = "ORTRES_ORTRESD_PATH";

const ARTIFACT_NAMES: Partial<Record<NodeJS.Platform, string>> = {
  win32: "ortresd-Windows",
  darwin: "ortresd-macOS",
  linux: "ortresd-Linux",
};

export class OrtresdMissingError extends Schema.TaggedError<OrtresdMissingError>()(
  "OrtresdMissingError",
  {
    lookedAt: Schema.Array(Schema.String),
    artifactName: Schema.String,
  },
) {
  override get message(): string {
    return [
      "The Ortres server (ortresd) is not built. Looked at:",
      ...this.lookedAt.map((file) => `  ${file}`),
      "Build it with `cargo build --release -p ortresd` in the folder `rust`, or download the one of a CI run:",
      "  gh run list --workflow rust-workspace.yml --branch main --status success --limit 1",
      `  gh run download <run-id> --name ${this.artifactName} --dir <folder>`,
      `and set ${ORTRESD_PATH_VARIABLE} to that file.`,
    ].join("\n");
  }
}

/** `ORTRES_ORTRESD_PATH`, else the newest Cargo output of `repoRoot`. */
export const resolveOrtresd = Effect.fn("resolveOrtresd")(function* (repoRoot: string) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const platform = yield* HostProcess.Platform;
  const configured = (yield* HostProcess.Environment)[ORTRESD_PATH_VARIABLE]?.trim();
  const name = platform === "win32" ? "ortresd.exe" : "ortresd";
  const candidates = configured
    ? [path.resolve(configured)]
    : ["release", "debug"].map((profile) => path.join(repoRoot, "rust/target", profile, name));
  let newest: { readonly file: string; readonly builtAt: number } | undefined;
  for (const file of candidates) {
    const info = yield* fs.stat(file).pipe(Effect.orElseSucceed(() => undefined));
    if (info?.type !== "File") continue;
    const builtAt = info.mtime._tag === "Some" ? info.mtime.value.getTime() : 0;
    if (newest === undefined || builtAt > newest.builtAt) newest = { file, builtAt };
  }
  if (newest !== undefined) return newest.file;
  return yield* new OrtresdMissingError({
    lookedAt: candidates,
    artifactName: ARTIFACT_NAMES[platform] ?? "ortresd-Linux",
  });
});

/** Arguments for a `t3` command, such as `["serve"]`, run by `ortresd` under its own name. */
export const t3Arguments = (args: ReadonlyArray<string>): ReadonlyArray<string> => [
  "--without-node",
  ...args,
];
