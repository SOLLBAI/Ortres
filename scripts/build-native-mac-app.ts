// @effect-diagnostics nodeBuiltinImport:off globalConsole:off
// Builds `Ortres Native.app` and its `.dmg` from programs that are built already. Run it on a Mac:
//
//   node scripts/build-native-mac-app.ts --build-version 0.3.0 --arch arm64 \
//     --app rust/crates/ortres-app/target/release/ortres-app \
//     --ortresd rust/target/release/ortresd \
//     --web-app-dir apps/web/dist --helpers-dir <folder of the native helpers>
//
// Without --identity or ORTRES_MAC_SIGN_IDENTITY the signature is ad hoc, which opens on the Mac
// that built it and nowhere else without a warning. Nothing is notarised or published.
import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import * as NodeUtil from "node:util";

import {
  ortresdAttachVersion,
  parseCargoPackageVersion,
  resolveDesktopBuildIconAssets,
} from "./build-desktop-artifact.ts";
import {
  checkMacApp,
  MAC_APP_NAME,
  macImageName,
  renderEntitlements,
  signingCommands,
  stageMacApp,
} from "./lib/native-mac-app.ts";
import { writeNativeLicenses } from "./lib/native-licenses.ts";
import { NATIVE_APP } from "./lib/native-package.ts";

const REPO_ROOT = NodePath.join(import.meta.dirname, "..");

const { values } = NodeUtil.parseArgs({
  options: {
    "build-version": { type: "string" },
    arch: { type: "string", default: "arm64" },
    app: { type: "string", default: "rust/crates/ortres-app/target/release/ortres-app" },
    ortresd: { type: "string", default: "rust/target/release/ortresd" },
    "web-app-dir": { type: "string", default: "apps/web/dist" },
    "helpers-dir": { type: "string" },
    "output-dir": { type: "string", default: "release/native" },
    identity: { type: "string" },
  },
});
const { "build-version": version, "helpers-dir": helpersDir, arch } = values;
if (!version || !helpersDir || (arch !== "x64" && arch !== "arm64")) {
  throw new Error(
    "Usage: build-native-mac-app.ts --build-version <version> --helpers-dir <folder> [--web-app-dir <folder>] [--arch arm64|x64] [--identity <name>]",
  );
}
// oxlint-disable-next-line t3code/no-global-process-runtime -- Standalone Node tooling has no Effect runtime.
if (process.platform !== "darwin") {
  throw new Error("The Mac app is built on a Mac.");
}
const identity = values.identity || process.env.ORTRES_MAC_SIGN_IDENTITY || "-";
const crateVersion = parseCargoPackageVersion(
  NodeFS.readFileSync(NodePath.join(REPO_ROOT, "rust/crates/ortresd/Cargo.toml"), "utf8"),
);
if (crateVersion === undefined) throw new Error("ortresd's Cargo.toml names no version.");

const run = (program: string, args: ReadonlyArray<string>) =>
  NodeChildProcess.execFileSync(program, args, { stdio: ["ignore", "ignore", "inherit"] });

const outputDir = NodePath.resolve(values["output-dir"]);
const bundle = NodePath.join(outputDir, MAC_APP_NAME);
const image = NodePath.join(outputDir, macImageName(version, arch));
const temp = NodeFS.mkdtempSync(NodePath.join(NodeOS.tmpdir(), "native-mac-app-"));
try {
  // sips and iconutil are part of macOS.
  const picture = NodePath.join(REPO_ROOT, resolveDesktopBuildIconAssets(version).macIconPng);
  const iconset = NodePath.join(temp, "icon.iconset");
  NodeFS.mkdirSync(iconset);
  for (const size of [16, 32, 128, 256, 512]) {
    for (const scale of [1, 2]) {
      const name = `icon_${size}x${size}${scale === 2 ? "@2x" : ""}.png`;
      const pixels = String(size * scale);
      run("sips", ["-z", pixels, pixels, picture, "--out", NodePath.join(iconset, name)]);
    }
  }
  const icon = NodePath.join(temp, "icon.icns");
  run("iconutil", ["-c", "icns", iconset, "-o", icon]);

  const licensesDir = NodePath.join(temp, "licenses");
  writeNativeLicenses({
    repoRoot: REPO_ROOT,
    folder: licensesDir,
    platform: "apple-darwin",
    arch,
  });

  stageMacApp({
    bundle,
    inputs: {
      app: NodePath.resolve(values.app),
      ortresd: NodePath.resolve(values.ortresd),
      webAppDir: NodePath.resolve(values["web-app-dir"]),
      helpersDir: NodePath.resolve(helpersDir),
      icon,
      licensesDir,
    },
    version,
    arch,
    ortresdVersion: ortresdAttachVersion(crateVersion, process.env.ORTRESD_GIT_SHA),
  });
  const problems = checkMacApp(bundle);
  if (problems.length > 0) throw new Error(`The app is not complete:\n${problems.join("\n")}`);

  const entitlements = NodePath.join(temp, "entitlements.plist");
  NodeFS.writeFileSync(entitlements, renderEntitlements());
  for (const args of signingCommands({ bundle, identity, entitlements })) run("codesign", args);

  const volume = NodePath.join(temp, "volume");
  NodeFS.mkdirSync(volume);
  run("ditto", [bundle, NodePath.join(volume, MAC_APP_NAME)]);
  NodeFS.symlinkSync("/Applications", NodePath.join(volume, "Applications"));
  run("hdiutil", [
    "create",
    "-volname",
    NATIVE_APP.productName,
    "-srcfolder",
    volume,
    "-fs",
    "HFS+",
    "-format",
    "UDZO",
    "-ov",
    image,
  ]);
  if (identity !== "-") run("codesign", ["--sign", identity, "--timestamp", image]);
} finally {
  NodeFS.rmSync(temp, { recursive: true, force: true });
}
console.log(`Wrote ${bundle}.`);
console.log(`Wrote ${image} (${String(NodeFS.statSync(image).size)} bytes).`);
