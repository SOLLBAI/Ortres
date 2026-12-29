// @effect-diagnostics nodeBuiltinImport:off globalConsole:off - Records which paths the real t3 uninstall --all looks for. It removes nothing.
import "./rust-golden-home.ts";
import { writeGolden } from "./rust-command-line-recorder.ts";

import * as NodePath from "node:path";

import type * as Path from "effect/Path";

import { collectCompleteRemovalCandidates } from "../src/cli/uninstall.ts";

const [target] = process.argv.slice(2);
if (target === undefined)
  throw new Error("Usage: rust-command-line-uninstall-golden.ts <output.json>");

const cases: ReadonlyArray<{
  readonly platform: NodeJS.Platform;
  readonly homeDir: string;
  readonly env: Readonly<Record<string, string>>;
}> = [
  { platform: "linux", homeDir: "/home/me", env: {} },
  {
    platform: "linux",
    homeDir: "/home/me",
    env: { XDG_CONFIG_HOME: " /srv/config/ ", XDG_CACHE_HOME: "/srv/../cache", XDG_DATA_HOME: " " },
  },
  // Every folder is the same one, so some paths come twice.
  {
    platform: "linux",
    homeDir: "/home/me",
    env: { XDG_CONFIG_HOME: "/srv", XDG_CACHE_HOME: "/srv", XDG_DATA_HOME: "/srv" },
  },
  { platform: "darwin", homeDir: "/Users/me", env: { XDG_CONFIG_HOME: "/srv" } },
  { platform: "win32", homeDir: "C:\\Users\\me", env: {} },
  {
    platform: "win32",
    homeDir: "C:\\Users\\me",
    env: { APPDATA: "D:\\Roaming", LOCALAPPDATA: "D:/Local/" },
  },
];

const recorded = cases.map((one) => {
  const path = (one.platform === "win32" ? NodePath.win32 : NodePath.posix) as unknown as Path.Path;
  return { ...one, paths: collectCompleteRemovalCandidates({ path, ...one }) };
});
writeGolden(NodePath.resolve(target), recorded);
console.log(`Recorded ${recorded.length} cases`);
