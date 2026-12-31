// @effect-diagnostics nodeBuiltinImport:off -- plain file work, shared by two command line tools.
// What `Ortres Native.app` consists of. The app looks for its programs in Contents/Resources
// (rust/crates/ortres-app/src/app/local_server/mod.rs).
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";
import Plist from "plist";

import { LICENSE_FILES } from "./native-licenses.ts";
import {
  isNativeVersion,
  NATIVE_APP,
  NATIVE_PARTS,
  type NativeArch,
  PACKAGE_FILE,
} from "./native-package.ts";

export const MAC_APP_NAME = `${NATIVE_APP.productName}.app`;
export const MAC_PROGRAM = "Contents/MacOS/ortres-app";
const RESOURCES = "Contents/Resources";
const INFO_PLIST = "Contents/Info.plist";
const ICON = "icon.icns";
const WEB_APP = "server/client";

/** Every program the Windows package has in a folder of its own, without the suffix. */
export const MAC_HELPERS: ReadonlyArray<string> = NATIVE_PARTS.filter((part) =>
  part.to.includes("/"),
).map((part) => part.to.replace(/\.exe$/, ""));

/** The Electron app's (scripts/build-desktop-artifact.ts). */
export const MAC_MINIMUM_SYSTEM = "13.0";

/** The Electron app's words, for what the native app, its server and its terminals do. */
export const MAC_USAGE_TEXTS = {
  NSLocalNetworkUsageDescription:
    "Ortres connects to devices on your local network for remote environments and commands run by terminals and coding agents.",
  NSMicrophoneUsageDescription:
    "Ortres lets commands run by terminals and coding agents use the microphone.",
} as const;

export function renderInfoPlist(version: string): string {
  // macOS takes three numbers, without a prerelease.
  const numbers = version.split("-", 1)[0] ?? "";
  return `${Plist.build({
    CFBundleDevelopmentRegion: "en",
    CFBundleDisplayName: NATIVE_APP.productName,
    CFBundleExecutable: NodePath.posix.basename(MAC_PROGRAM),
    CFBundleIconFile: ICON,
    CFBundleIdentifier: NATIVE_APP.id,
    CFBundleInfoDictionaryVersion: "6.0",
    CFBundleName: NATIVE_APP.productName,
    CFBundlePackageType: "APPL",
    CFBundleShortVersionString: numbers,
    CFBundleVersion: numbers,
    LSApplicationCategoryType: "public.app-category.developer-tools",
    LSMinimumSystemVersion: MAC_MINIMUM_SYSTEM,
    NSHighResolutionCapable: true,
    ...MAC_USAGE_TEXTS,
  })}\n`;
}

/** The hardened runtime denies the microphone, with no prompt, unless a program claims it. */
export const renderEntitlements = (): string =>
  `${Plist.build({ "com.apple.security.device.audio-input": true })}\n`;

export interface MacInputs {
  /** `ortres-app`. */
  readonly app: string;
  readonly ortresd: string;
  /** The built web app. */
  readonly webAppDir: string;
  /** As `NativeInputs.helpersDir`, with programs built for macOS. */
  readonly helpersDir: string;
  /** An `.icns` file. */
  readonly icon: string;
  /** What writeNativeLicenses wrote. */
  readonly licensesDir: string;
}

/**
 * Makes `bundle` from the parts. Only a bundle this function made, or an empty folder, is replaced.
 */
export function stageMacApp(input: {
  readonly bundle: string;
  readonly inputs: MacInputs;
  readonly version: string;
  readonly arch: NativeArch;
  readonly ortresdVersion: string;
}): void {
  const { bundle, inputs, version, arch } = input;
  if (!isNativeVersion(version)) {
    throw new Error(`${version} is not a version such as 1.2.3 or 1.2.3-beta.1.`);
  }
  const resources = NodePath.join(bundle, RESOURCES);
  const sources = [
    { source: inputs.app, to: NodePath.join(bundle, MAC_PROGRAM) },
    { source: inputs.icon, to: NodePath.join(resources, ICON) },
    ...MAC_HELPERS.map((helper) => {
      const name = NodePath.posix.basename(helper);
      const source = name === "ortresd" ? inputs.ortresd : NodePath.join(inputs.helpersDir, name);
      return { source, to: NodePath.join(resources, helper) };
    }),
    {
      source: NodePath.join(inputs.helpersDir, "js-helper"),
      to: NodePath.join(resources, "ortresd"),
    },
    { source: inputs.webAppDir, to: NodePath.join(resources, WEB_APP) },
    { source: inputs.licensesDir, to: NodePath.join(resources, "licenses") },
  ];
  for (const { source } of sources) {
    if (!NodeFS.existsSync(source)) {
      throw new Error(`There is nothing at ${source}. Build it first.`);
    }
  }
  const description = NodePath.join(resources, PACKAGE_FILE);
  if (NodeFS.existsSync(bundle)) {
    if (!NodeFS.existsSync(description) && NodeFS.readdirSync(bundle).length > 0) {
      throw new Error(`${bundle} holds other files. Choose an empty folder.`);
    }
    NodeFS.rmSync(bundle, { recursive: true });
  }
  NodeFS.mkdirSync(resources, { recursive: true });
  // First, so that a stage that was cut short is known as ours.
  NodeFS.writeFileSync(
    description,
    `${JSON.stringify({ version, arch, updates: null }, null, 2)}\n`,
  );
  for (const { source, to } of sources) {
    // A link would point outside the bundle, which `codesign` refuses.
    NodeFS.cpSync(source, to, { recursive: true, dereference: true });
  }
  NodeFS.writeFileSync(
    NodePath.join(resources, "ortresd/ortresd-version.json"),
    `${JSON.stringify({ version: input.ortresdVersion })}\n`,
  );
  NodeFS.writeFileSync(NodePath.join(bundle, INFO_PLIST), renderInfoPlist(version));
}

const MACH_O_64 = 0xfeedfacf;
const UNIVERSAL = 0xcafebabe;
const CPU: Readonly<Record<number, NativeArch>> = { 0x01000007: "x64", 0x0100000c: "arm64" };

/** The machines a Mac program or library is for, or undefined for any other file. */
export function machArchs(path: string): ReadonlyArray<NativeArch | "other"> | undefined {
  const file = NodeFS.openSync(path, "r");
  try {
    const head = Buffer.alloc(4096);
    const read = NodeFS.readSync(file, head, 0, head.length, 0);
    if (read < 8) return;
    if (head.readUInt32LE(0) === MACH_O_64) return [CPU[head.readUInt32LE(4)] ?? "other"];
    if (head.readUInt32BE(0) !== UNIVERSAL) return;
    // Java's class files start the same way; their next number is far larger.
    const count = head.readUInt32BE(4);
    if (count === 0 || count > 8 || read < 8 + count * 20) return;
    return Array.from({ length: count }, (_, i) => CPU[head.readUInt32BE(8 + i * 20)] ?? "other");
  } finally {
    NodeFS.closeSync(file);
  }
}

const listFiles = (folder: string): ReadonlyArray<string> =>
  NodeFS.readdirSync(folder, { recursive: true, withFileTypes: true })
    .filter((entry) => !entry.isDirectory())
    .map((entry) =>
      NodePath.relative(folder, NodePath.join(entry.parentPath, entry.name)).replaceAll("\\", "/"),
    )
    .toSorted();

/** Mac code inside the bundle, deepest first, as `codesign` wants it signed before the bundle. */
export const nestedCode = (bundle: string): ReadonlyArray<string> =>
  listFiles(bundle)
    .filter((path) => path !== MAC_PROGRAM && machArchs(NodePath.join(bundle, path)) !== undefined)
    .toSorted((left, right) => right.split("/").length - left.split("/").length)
    .map((path) => NodePath.join(bundle, path));

/** The arguments of every `codesign` call, in order. The bundle comes last. */
export function signingCommands(input: {
  readonly bundle: string;
  readonly identity: string;
  readonly entitlements: string;
}): ReadonlyArray<ReadonlyArray<string>> {
  const { bundle, identity, entitlements } = input;
  // Notarising needs Apple's timestamp, which an ad hoc signature cannot have.
  const timestamp = identity === "-" ? "--timestamp=none" : "--timestamp";
  return [...nestedCode(bundle), bundle].map((path) => [
    "--force",
    "--sign",
    identity,
    "--options",
    "runtime",
    timestamp,
    "--entitlements",
    entitlements,
    path,
  ]);
}

/** ortresd starts it for Cursor, Muse Code and speech. */
const jsHelperFiles = (arch: NativeArch): ReadonlyArray<string> =>
  [
    "ortres-js-helper.mjs",
    "node_modules/@cursor/sdk/package.json",
    `node_modules/@cursor/sdk-darwin-${arch}/package.json`,
    "node_modules/transcribe-cpp/package.json",
    `node_modules/@transcribe-cpp/darwin-${arch === "arm64" ? "arm64-metal" : "x64-cpu"}/package.json`,
    `node_modules/@koromix/koffi-darwin-${arch}/package.json`,
  ].map((path) => `ortresd/${path}`);

/** Everything wrong with a bundle, but for its signature; empty when nothing is. */
export function checkMacApp(bundle: string): ReadonlyArray<string> {
  let description: { readonly version: string; readonly arch: NativeArch };
  try {
    description = JSON.parse(
      NodeFS.readFileSync(NodePath.join(bundle, RESOURCES, PACKAGE_FILE), "utf8"),
    );
  } catch {
    return [`${RESOURCES}/${PACKAGE_FILE} is missing or not valid`];
  }
  const { version, arch } = description;
  const problems: Array<string> = [];
  if (!isNativeVersion(version)) problems.push("its version is not valid");
  const found = new Set(listFiles(bundle));
  for (const program of [MAC_PROGRAM, ...MAC_HELPERS.map((path) => `${RESOURCES}/${path}`)]) {
    const archs = found.has(program) ? machArchs(NodePath.join(bundle, program)) : undefined;
    if (!archs?.includes(arch)) {
      problems.push(
        `${program} is ${archs?.join(", ") ?? "missing or not a program"}, not ${arch}`,
      );
    }
  }
  const files = [
    ICON,
    `${WEB_APP}/index.html`,
    ...LICENSE_FILES.map((name) => `licenses/${name}`),
    ...jsHelperFiles(arch),
  ];
  for (const path of [INFO_PLIST, ...files.map((name) => `${RESOURCES}/${name}`)]) {
    if (!found.has(path)) problems.push(`${path} is missing`);
  }
  for (const path of found) {
    if (/(?:^|\/)(?:t3|node)$/.test(path)) problems.push(`${path} belongs to Node`);
    if (/(?:^|\/)(?:app\.asar|Electron Framework)$/.test(path)) {
      problems.push(`${path} belongs to Electron`);
    }
  }
  return problems;
}

export const macImageName = (version: string, arch: NativeArch): string =>
  `Ortres-Native-${version}-${arch}.dmg`;
