/** What a CLI archive holds, for the script that packs it and the one that tries it. */

import { SPEECH_LIBRARIES } from "./speech-engine.ts";

/** The Cursor SDK has no programs for Windows on ARM. */
const hasCursorPrograms = (platformKey: string) => platformKey !== "win32-arm64";

/** Of build-js-helper.ts, which writes into `outDir`. */
export const jsHelperArguments = (platformKey: string, outDir: string): ReadonlyArray<string> => [
  "--out",
  outDir,
  ...(hasCursorPrograms(platformKey) ? ["--sdk-platform", platformKey] : []),
  "--speech-platform",
  platformKey,
];

/**
 * Files that ortresd looks for beside its own program, one for each part of the archive.
 * `platformKey` is `linux-x64`.
 */
export function cliArchiveFiles(platformKey: string): ReadonlyArray<string> {
  const exe = platformKey.startsWith("win32") ? ".exe" : "";
  const speechLibrary = SPEECH_LIBRARIES[platformKey];
  return [
    `t3${exe}`,
    // `installed_web_app` in without_node/options.rs.
    "client/index.html",
    `resource-monitor/${platformKey}/t3-resource-monitor${exe}`,
    // `installed_helper` in without_node/js_helper.rs, and what the helper imports.
    "ortres-js-helper.mjs",
    "node_modules/@cursor/sdk/package.json",
    ...(hasCursorPrograms(platformKey)
      ? [`node_modules/@cursor/sdk-${platformKey}/package.json`]
      : []),
    ...(speechLibrary === undefined
      ? []
      : [
          "node_modules/transcribe-cpp/package.json",
          `node_modules/@transcribe-cpp/${speechLibrary}/package.json`,
          `node_modules/@koromix/koffi-${platformKey}/package.json`,
        ]),
  ];
}
