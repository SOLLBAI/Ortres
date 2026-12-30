// @effect-diagnostics nodeBuiltinImport:off -- plain file work, shared by two command line tools.
// What a version of the native Windows app consists of. The app reads the two JSON files in
// rust/crates/ortres-desktop/src/update/package.rs, and the feed in feed.rs beside it.
import * as NodeCrypto from "node:crypto";
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import { serializeUpdateManifest } from "./update-manifest.ts";

export type NativeArch = "x64" | "arm64";

/** Everything Windows and the installer know the app by. None of it is the Electron app's. */
export const NATIVE_APP = {
  id: "com.sollbai.ortres.native",
  productName: "Ortres Native",
  company: "Ortres",
} as const;

export const PACKAGE_FILE = "ortres-package.json";
export const FILES_FILE = "ortres-files.json";

export interface NativeInputs {
  /** Holds the two programs of the crate `ortres-desktop`. */
  readonly desktopDir: string;
  readonly ortresd: string;
  /**
   * The unpacked archive of scripts/build-cli-archive.ts: the Node server with its runtime. A
   * package without Node takes only the built web app, which the archive has in `client`.
   */
  readonly serverDir: string | { readonly webApp: string };
  /** Holds what `cargo build` made of native/agent-host and native/acp-mcp-bridge, and
   * for a package without Node of native/resource-monitor and, in `js-helper`, what
   * apps/server/scripts/build-js-helper.ts wrote. */
  readonly helpersDir: string;
}

const NODE_SERVER = "server/t3.exe";

interface NativePart {
  readonly to: string;
  readonly from: (inputs: NativeInputs) => string;
  /** The program that shows the part is there and for the right machine. */
  readonly program: string;
  /** The Node server has its own. */
  readonly onlyWithoutNode?: true;
}

export const NATIVE_PARTS: ReadonlyArray<NativePart> = [
  {
    to: "ortres-desktop.exe",
    from: ({ desktopDir }) => NodePath.join(desktopDir, "ortres-desktop.exe"),
    program: "ortres-desktop.exe",
  },
  {
    to: "ortres-launcher.exe",
    from: ({ desktopDir }) => NodePath.join(desktopDir, "ortres-launcher.exe"),
    program: "ortres-launcher.exe",
  },
  { to: "ortresd/ortresd.exe", from: ({ ortresd }) => ortresd, program: "ortresd/ortresd.exe" },
  // ortresd finds these two beside its own folder; the app names them to the Node server
  // (rust/crates/ortres-desktop/src/local_server/keeper.rs).
  {
    to: "agent-host/m3-agent-host.exe",
    from: ({ helpersDir }) => NodePath.join(helpersDir, "m3-agent-host.exe"),
    program: "agent-host/m3-agent-host.exe",
  },
  {
    to: "acp-mcp-bridge/t3-acp-mcp-bridge.exe",
    from: ({ helpersDir }) => NodePath.join(helpersDir, "t3-acp-mcp-bridge.exe"),
    program: "acp-mcp-bridge/t3-acp-mcp-bridge.exe",
  },
  {
    to: "resource-monitor/t3-resource-monitor.exe",
    from: ({ helpersDir }) => NodePath.join(helpersDir, "t3-resource-monitor.exe"),
    program: "resource-monitor/t3-resource-monitor.exe",
    onlyWithoutNode: true,
  },
  // The Node server, for what ortresd does not do yet. A package without Node leaves it out.
  {
    to: "server",
    from: ({ serverDir }) => (typeof serverDir === "string" ? serverDir : serverDir.webApp),
    program: NODE_SERVER,
  },
];

/** The app gives it to ortresd when no Node server is there to serve it (keeper.rs). */
const WEB_APP = "server/client";

/**
 * Files the server's archive brings along that no program here would miss before a user does. The
 * Cursor SDK has no build for Windows on ARM.
 */
const SERVER_FILES: Readonly<Record<NativeArch, ReadonlyArray<string>>> = {
  x64: ["server/node_modules/@cursor/sdk-win32-x64/package.json"],
  arm64: [],
};

/** ortresd starts it for Cursor, Muse Code and speech when no Node server is there to do it. */
const JS_HELPER_FILES: Readonly<Record<NativeArch, ReadonlyArray<string>>> = {
  x64: [
    "ortresd/ortres-js-helper.mjs",
    "ortresd/node_modules/@cursor/sdk/package.json",
    "ortresd/node_modules/@cursor/sdk-win32-x64/package.json",
    "ortresd/node_modules/transcribe-cpp/package.json",
    "ortresd/node_modules/@transcribe-cpp/win32-x64-cpu-vulkan/transcribe.dll",
    "ortresd/node_modules/@koromix/koffi-win32-x64/package.json",
  ],
  // Speech has no engine there either.
  arm64: ["ortresd/ortres-js-helper.mjs", "ortresd/node_modules/@cursor/sdk/package.json"],
};

export interface UpdateSource {
  readonly feed: string;
  readonly publisher: string;
}

export interface NativePackage {
  readonly version: string;
  readonly arch: NativeArch;
  readonly updates: UpdateSource | null;
  /** Without the Node server; the app then runs ortresd alone. */
  readonly withoutNode?: true;
}

interface PackagedFile {
  readonly path: string;
  readonly size: number;
  readonly sha256: string;
}

/** `is_version` in rust/crates/ortres-desktop/src/update/root.rs. */
export const isNativeVersion = (version: string): boolean =>
  /^\d+\.\d+\.\d+(?:-(?:[0-9A-Za-z.-]*[0-9A-Za-z]))?$/.test(version);

/** The four numbers Windows wants in a program's version resource. */
export const numericVersion = (version: string): string => `${version.split("-", 1)[0] ?? ""}.0`;

export const nativeInstallerName = (version: string, arch: NativeArch): string =>
  `Ortres-Native-${version}-${arch}.exe`;

/** `file_name` in rust/crates/ortres-desktop/src/update/feed.rs. */
export const nativeFeedName = (version: string): string =>
  /-nightly\.\d{8}\.\d+$/.test(version) ? "native-nightly.yml" : "native-latest.yml";

/** Refuses what the updater of the finished app would refuse, before anything is built. */
export function resolveUpdateSource(input: {
  readonly feed: string | undefined;
  readonly publisher: string | undefined;
  readonly signed: boolean;
}): UpdateSource | null {
  const feed = input.feed?.trim();
  const publisher = input.publisher?.trim();
  if (!feed) return null;
  if (!input.signed || !publisher) {
    throw new Error("A build with an update feed has to be signed and to name its publisher.");
  }
  const { protocol, hostname } = new URL(feed);
  const local = hostname === "localhost" || hostname === "127.0.0.1" || hostname === "[::1]";
  if (protocol !== "https:" && !(local && protocol === "http:")) {
    throw new Error(`The update feed has to be an https address, not ${feed}.`);
  }
  return { feed: feed.replace(/\/+$/, ""), publisher };
}

const hashFile = (path: string, algorithm: "sha256" | "sha512", encoding: "hex" | "base64") => {
  const hash = NodeCrypto.createHash(algorithm);
  const file = NodeFS.openSync(path, "r");
  try {
    const buffer = Buffer.allocUnsafe(1024 * 1024);
    for (;;) {
      const read = NodeFS.readSync(file, buffer);
      if (read === 0) return hash.digest(encoding);
      hash.update(buffer.subarray(0, read));
    }
  } finally {
    NodeFS.closeSync(file);
  }
};

const listFiles = (folder: string): ReadonlyArray<string> =>
  NodeFS.readdirSync(folder, { recursive: true, withFileTypes: true })
    .filter((entry) => !entry.isDirectory())
    .map((entry) =>
      NodePath.relative(folder, NodePath.join(entry.parentPath, entry.name)).replaceAll("\\", "/"),
    )
    .toSorted();

/**
 * Copies the parts into `folder`. Only a folder this function made, or an empty one, is cleared
 * for them.
 */
export function stagePackage(input: {
  readonly folder: string;
  readonly inputs: NativeInputs;
  readonly package: NativePackage;
  /** ortresd's own, which `t3` compares with what the binary says (packages/shared/src/ortresdAttach.ts). */
  readonly ortresdVersion: string;
}): void {
  const { folder } = input;
  const withoutNode = typeof input.inputs.serverDir !== "string";
  if (withoutNode !== (input.package.withoutNode === true)) {
    throw new Error("The package has to say whether the Node server is in it.");
  }
  if (!isNativeVersion(input.package.version)) {
    throw new Error(`${input.package.version} is not a version such as 1.2.3 or 1.2.3-beta.1.`);
  }
  const parts = NATIVE_PARTS.filter((part) => withoutNode || !part.onlyWithoutNode).map((part) => ({
    ...part,
    to: withoutNode && part.program === NODE_SERVER ? WEB_APP : part.to,
    source: part.from(input.inputs),
  }));
  const sources = parts.map(({ source, to }) => ({ source, to }));
  if (withoutNode) {
    sources.push({ source: NodePath.join(input.inputs.helpersDir, "js-helper"), to: "ortresd" });
  }
  for (const { source } of sources) {
    if (!NodeFS.existsSync(source))
      throw new Error(`There is nothing at ${source}. Build it first.`);
  }
  if (NodeFS.existsSync(folder)) {
    const ours = NodeFS.existsSync(NodePath.join(folder, PACKAGE_FILE));
    if (!ours && NodeFS.readdirSync(folder).length > 0) {
      throw new Error(`${folder} holds other files. Choose an empty folder.`);
    }
    NodeFS.rmSync(folder, { recursive: true });
  }
  NodeFS.mkdirSync(folder, { recursive: true });
  // First, so that a stage that was cut short is known as ours.
  NodeFS.writeFileSync(
    NodePath.join(folder, PACKAGE_FILE),
    `${JSON.stringify(input.package, null, 2)}\n`,
  );
  for (const { source, to } of sources) {
    // Links would point outside the package once it is installed.
    NodeFS.cpSync(source, NodePath.join(folder, to), { recursive: true, dereference: true });
  }
  NodeFS.writeFileSync(
    NodePath.join(folder, "ortresd/ortresd-version.json"),
    `${JSON.stringify({ version: input.ortresdVersion })}\n`,
  );
}

/** Lists the files as they will be installed, so it comes after signing. */
export function writeFileList(folder: string): void {
  const files: ReadonlyArray<PackagedFile> = listFiles(folder)
    .filter((path) => path !== FILES_FILE)
    .map((path) => {
      const file = NodePath.join(folder, path);
      return { path, size: NodeFS.statSync(file).size, sha256: hashFile(file, "sha256", "hex") };
    });
  NodeFS.writeFileSync(NodePath.join(folder, FILES_FILE), `${JSON.stringify(files)}\n`);
}

/** Windows code: what gets a signature. */
export const signableFiles = (folder: string): ReadonlyArray<string> =>
  listFiles(folder)
    .filter((path) => /\.(?:exe|dll|node)$/i.test(path))
    .map((path) => NodePath.join(folder, path));

/** The machine a Windows program is for, or undefined for any other file. */
function programArch(path: string): NativeArch | "other" | undefined {
  const file = NodeFS.openSync(path, "r");
  try {
    const dos = Buffer.alloc(64);
    if (NodeFS.readSync(file, dos, 0, 64, 0) < 64 || dos.toString("latin1", 0, 2) !== "MZ") return;
    const pe = Buffer.alloc(6);
    if (NodeFS.readSync(file, pe, 0, 6, dos.readUInt32LE(0x3c)) < 6) return;
    if (pe.toString("latin1", 0, 4) !== "PE\0\0") return;
    const machine = pe.readUInt16LE(4);
    return machine === 0x8664 ? "x64" : machine === 0xaa64 ? "arm64" : "other";
  } finally {
    NodeFS.closeSync(file);
  }
}

// Only Electron ships these.
const ELECTRON_FILE =
  /(?:^|\/)(?:electron\.exe|app\.asar|icudtl\.dat|chrome_\d+_percent\.pak|v8_context_snapshot\.bin)$/i;

/**
 * NSIS cannot write paths of 260 characters. This leaves 110 for
 * `C:\Users\<name>\AppData\Local\Programs\Ortres Native\versions\<version>.partial\`.
 */
export const LONGEST_PATH = 150;

/** Everything wrong with a package; empty when it can be installed. */
export function checkPackage(folder: string): ReadonlyArray<string> {
  const problems: Array<string> = [];
  const read = (name: string): unknown => {
    try {
      return JSON.parse(NodeFS.readFileSync(NodePath.join(folder, name), "utf8"));
    } catch {
      problems.push(`${name} is missing or not valid`);
      return undefined;
    }
  };
  const description = read(PACKAGE_FILE) as NativePackage | undefined;
  const listed = (read(FILES_FILE) as ReadonlyArray<PackagedFile> | undefined) ?? [];
  if (description === undefined) return problems;
  if (!isNativeVersion(description.version)) problems.push("its version is not valid");

  const { withoutNode = false } = description;
  for (const { program, onlyWithoutNode = false } of NATIVE_PARTS) {
    if (withoutNode ? program === NODE_SERVER : onlyWithoutNode) continue;
    const path = NodePath.join(folder, program);
    const arch = NodeFS.existsSync(path) ? programArch(path) : undefined;
    if (arch !== description.arch) {
      problems.push(`${program} is ${arch ?? "missing or not a program"}, not ${description.arch}`);
    }
  }
  const found = new Set(listFiles(folder));
  const webApp = `${WEB_APP}/index.html`;
  const needed = (withoutNode ? JS_HELPER_FILES : SERVER_FILES)[description.arch] ?? [];
  for (const path of [webApp, ...needed]) {
    if (!found.has(path)) problems.push(`${path} is missing`);
  }
  if (withoutNode) {
    for (const path of found) {
      if (/(?:^|\/)(?:t3|node)\.exe$/i.test(path)) problems.push(`${path} belongs to Node`);
    }
  }
  found.delete(FILES_FILE);
  for (const { path, size, sha256 } of listed) {
    const file = NodePath.join(folder, path);
    if (!found.delete(path)) problems.push(`${path} is missing`);
    else if (NodeFS.statSync(file).size !== size || hashFile(file, "sha256", "hex") !== sha256) {
      problems.push(`${path} is damaged`);
    }
    if (ELECTRON_FILE.test(path)) problems.push(`${path} belongs to Electron`);
    if (path.length > LONGEST_PATH) problems.push(`${path} is too long to install`);
  }
  for (const path of found) problems.push(`${path} is not listed`);
  return problems;
}

export function writeFeed(input: {
  readonly folder: string;
  readonly version: string;
  readonly arch: NativeArch;
  readonly releaseDate: string;
}): string {
  const url = nativeInstallerName(input.version, input.arch);
  const installer = NodePath.join(input.folder, url);
  const feed = NodePath.join(input.folder, nativeFeedName(input.version));
  NodeFS.writeFileSync(
    feed,
    serializeUpdateManifest(
      {
        version: input.version,
        releaseDate: input.releaseDate,
        files: [
          {
            url,
            sha512: hashFile(installer, "sha512", "base64"),
            size: NodeFS.statSync(installer).size,
          },
        ],
        extras: {},
      },
      { platformLabel: "Windows" },
    ),
  );
  return feed;
}

/** Whether a feed file describes the installers beside it. */
export function checkFeed(
  folder: string,
  files: ReadonlyArray<{ readonly url: string; readonly sha512: string; readonly size: number }>,
): ReadonlyArray<string> {
  return files.flatMap(({ url, sha512, size }) => {
    const installer = NodePath.join(folder, url);
    if (!NodeFS.existsSync(installer)) return [`${url} is missing`];
    const same =
      NodeFS.statSync(installer).size === size &&
      hashFile(installer, "sha512", "base64") === sha512;
    return same ? [] : [`${url} is not the file the feed describes`];
  });
}
