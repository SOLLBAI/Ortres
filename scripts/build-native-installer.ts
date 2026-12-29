// @effect-diagnostics nodeBuiltinImport:off globalConsole:off globalDate:off
// Builds the Windows installer of the native app (no Electron) from programs that are built
// already. Run it on Windows:
//
//   node scripts/build-native-installer.ts --build-version 0.3.0 --arch x64 \
//     --desktop-dir rust/target/release --ortresd rust/target/release/ortresd.exe \
//     --server-dir <unpacked build-cli-archive zip> --helpers-dir <folder of the native helpers>
//
// --web-app-dir <built web app> in the place of --server-dir leaves the Node server out.
//
// The output folder gets the installer, its package/ folder for verify-native-installer.ts and,
// with --update-feed, the feed file. Nothing is published.
import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodeModule from "node:module";
import * as NodePath from "node:path";
import * as NodeURL from "node:url";
import * as NodeUtil from "node:util";

import {
  ortresdAttachVersion,
  parseCargoPackageVersion,
  resolveDesktopBuildIconAssets,
} from "./build-desktop-artifact.ts";
import {
  checkPackage,
  NATIVE_APP,
  nativeInstallerName,
  numericVersion,
  resolveUpdateSource,
  signableFiles,
  stagePackage,
  writeFeed,
  writeFileList,
} from "./lib/native-package.ts";
import sign from "./lib/windows-jsign.ts";

const REPO_ROOT = NodePath.join(import.meta.dirname, "..");

interface Makensis {
  readonly path: string;
  readonly env?: Readonly<Record<string, string>>;
}

/** The NSIS that electron-builder builds the Electron app's installer with, by its checksum. */
async function electronBuilderMakensis(): Promise<Makensis> {
  const fromDesktop = NodeModule.createRequire(
    NodePath.join(REPO_ROOT, "apps/desktop/package.json"),
  );
  const fromBuilder = NodeModule.createRequire(fromDesktop.resolve("electron-builder"));
  const toolset = NodeURL.pathToFileURL(
    fromBuilder.resolve("app-builder-lib/out/toolsets/windows.js"),
  );
  const { getMakeNsisPath } = (await import(toolset.href)) as {
    readonly getMakeNsisPath: (version?: string, custom?: undefined) => Promise<Makensis>;
  };
  return getMakeNsisPath();
}

const { values } = NodeUtil.parseArgs({
  options: {
    "build-version": { type: "string" },
    arch: { type: "string", default: "x64" },
    "desktop-dir": { type: "string", default: "rust/target/release" },
    ortresd: { type: "string", default: "rust/target/release/ortresd.exe" },
    "server-dir": { type: "string" },
    "web-app-dir": { type: "string" },
    "helpers-dir": { type: "string" },
    "output-dir": { type: "string", default: "release/native" },
    // Azure Trusted Signing through jsign, as scripts/lib/windows-jsign.ts reads it.
    signed: { type: "boolean", default: false },
    // The address of the folder that will hold the feed file and the installers.
    "update-feed": { type: "string" },
    publisher: { type: "string" },
  },
});
const {
  "build-version": version,
  "server-dir": serverDir,
  "web-app-dir": webAppDir,
  "helpers-dir": helpersDir,
  arch,
} = values;
const server = serverDir
  ? NodePath.resolve(serverDir)
  : webAppDir
    ? { webApp: NodePath.resolve(webAppDir) }
    : undefined;
const isBoth = Boolean(serverDir && webAppDir);
if (!version || !server || isBoth || !helpersDir || (arch !== "x64" && arch !== "arm64")) {
  throw new Error(
    "Usage: build-native-installer.ts --build-version <version> (--server-dir|--web-app-dir) <folder> --helpers-dir <folder> [--arch x64|arm64]",
  );
}
// oxlint-disable-next-line t3code/no-global-process-runtime -- Standalone Node tooling has no Effect runtime.
if (process.platform !== "win32") {
  throw new Error("The installer is built on Windows.");
}
const updates = resolveUpdateSource({
  feed: values["update-feed"],
  publisher: values.publisher,
  signed: values.signed,
});
const crateVersion = parseCargoPackageVersion(
  NodeFS.readFileSync(NodePath.join(REPO_ROOT, "rust/crates/ortresd/Cargo.toml"), "utf8"),
);
if (crateVersion === undefined) throw new Error("ortresd's Cargo.toml names no version.");

const outputDir = NodePath.resolve(values["output-dir"]);
const packageDir = NodePath.join(outputDir, "package");
stagePackage({
  folder: packageDir,
  inputs: {
    desktopDir: NodePath.resolve(values["desktop-dir"]),
    ortresd: NodePath.resolve(values.ortresd),
    serverDir: server,
    helpersDir: NodePath.resolve(helpersDir),
  },
  package: {
    version,
    arch,
    updates,
    ...(typeof server === "string" ? {} : { withoutNode: true as const }),
  },
  ortresdVersion: ortresdAttachVersion(crateVersion, process.env.ORTRESD_GIT_SHA),
});
if (values.signed) {
  for (const file of signableFiles(packageDir)) await sign({ path: file });
}
writeFileList(packageDir);
const problems = checkPackage(packageDir);
if (problems.length > 0) throw new Error(`The package is not valid:\n${problems.join("\n")}`);

const installer = NodePath.join(outputDir, nativeInstallerName(version, arch));
const icon = NodePath.join(REPO_ROOT, resolveDesktopBuildIconAssets(version).windowsIconIco);
const defines = {
  PRODUCT_NAME: NATIVE_APP.productName,
  APP_ID: NATIVE_APP.id,
  COMPANY: NATIVE_APP.company,
  VERSION: version,
  NUMERIC_VERSION: numericVersion(version),
  ICON: icon,
  PAYLOAD: packageDir,
  OUT_FILE: installer,
};
const makensis = await electronBuilderMakensis();
NodeChildProcess.execFileSync(
  makensis.path,
  [
    // A warning is an error.
    "-WX",
    "-V2",
    "-INPUTCHARSET",
    "UTF8",
    ...Object.entries(defines).map(([name, value]) => `-D${name}=${value}`),
    NodePath.join(REPO_ROOT, "rust/crates/ortres-desktop/packaging/installer.nsi"),
  ],
  { stdio: "inherit", env: { ...process.env, ...makensis.env } },
);
if (values.signed) await sign({ path: installer });
console.log(`Wrote ${installer} (${String(NodeFS.statSync(installer).size)} bytes).`);
if (updates !== null) {
  const releaseDate = new Date().toISOString();
  console.log(`Wrote ${writeFeed({ folder: outputDir, version, arch, releaseDate })}.`);
}
