// @effect-diagnostics nodeBuiltinImport:off -- plain file work, shared by two command line tools.
// The engine that writes recordings down, as `ortres-js-helper.mjs speech` finds it beside itself.
import * as NodeFS from "node:fs";
import * as NodeModule from "node:module";
import * as NodePath from "node:path";

/** The native library for each platform; others have no engine. */
export const SPEECH_LIBRARIES: Readonly<Record<string, string>> = {
  "darwin-arm64": "darwin-arm64-metal",
  "darwin-x64": "darwin-x64-cpu",
  "linux-arm64": "linux-arm64-cpu-vulkan",
  "linux-x64": "linux-x64-cpu-vulkan",
  "win32-x64": "win32-x64-cpu-vulkan",
};

function packageDir(from: string, name: string): string {
  const paths = NodeModule.createRequire(from).resolve.paths(name) ?? [];
  const found = paths
    .map((path) => NodePath.join(path, name))
    .find((path) => NodeFS.existsSync(NodePath.join(path, "package.json")));
  if (found === undefined) throw new Error(`${name} is not installed.`);
  return NodeFS.realpathSync(found);
}

/** Copies the engine for `platforms` (`win32-x64`) into `modules`, as installed for `from`. */
export function copySpeechEngine(input: {
  /** A file whose `node_modules` has `transcribe-cpp`. */
  readonly from: string;
  readonly modules: string;
  readonly platforms: ReadonlyArray<string>;
}): void {
  const copy = (source: string, name: string, files?: ReadonlyArray<string>) => {
    for (const file of files ?? [""]) {
      NodeFS.cpSync(NodePath.join(source, file), NodePath.join(input.modules, name, file), {
        recursive: true,
        dereference: true,
        filter: (path) => !path.endsWith(".d.ts"),
      });
    }
  };
  for (const platform of input.platforms) {
    const library = SPEECH_LIBRARIES[platform];
    if (library === undefined) continue;
    const engine = packageDir(input.from, "transcribe-cpp");
    const ofEngine = NodePath.join(engine, "package.json");
    const koffi = packageDir(ofEngine, "koffi");
    copy(engine, "transcribe-cpp", ["package.json", "LICENSE", "dist"]);
    copy(packageDir(ofEngine, `@transcribe-cpp/${library}`), `@transcribe-cpp/${library}`);
    // The rest of the package is its C++ source.
    copy(koffi, "koffi", [
      "package.json",
      "LICENSE.txt",
      "index.js",
      "src/koffi/index.js",
      "src/koffi/src/static.js",
    ]);
    const native = `@koromix/koffi-${platform}`;
    copy(packageDir(NodePath.join(koffi, "package.json"), native), native);
  }
}
