// @effect-diagnostics nodeBuiltinImport:off -- the code under test works on plain files.
import * as NodeFS from "node:fs";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import { afterEach, beforeEach, describe, expect, it } from "vite-plus/test";

import {
  checkFeed,
  checkPackage,
  FILES_FILE,
  isNativeVersion,
  LONGEST_PATH,
  NATIVE_APP,
  NATIVE_PARTS,
  nativeFeedName,
  nativeInstallerName,
  numericVersion,
  PACKAGE_FILE,
  resolveUpdateSource,
  signableFiles,
  stagePackage,
  writeFeed,
  writeFileList,
} from "./lib/native-package.ts";
import { parseUpdateManifest } from "./lib/update-manifest.ts";

const REPO_ROOT = NodePath.join(import.meta.dirname, "..");
const readSource = (path: string) => NodeFS.readFileSync(NodePath.join(REPO_ROOT, path), "utf8");

/** The smallest file that says which machine it is for. */
function program(machine: number): Buffer {
  const bytes = Buffer.alloc(80);
  bytes.write("MZ", 0, "latin1");
  bytes.writeUInt32LE(64, 0x3c);
  bytes.write("PE\0\0", 64, "latin1");
  bytes.writeUInt16LE(machine, 68);
  return bytes;
}

const CURSOR_SDK = "node_modules/@cursor/sdk-win32-x64/package.json";

let temp: string;
const write = (path: string, contents: string | Buffer) => {
  const file = NodePath.join(temp, path);
  NodeFS.mkdirSync(NodePath.dirname(file), { recursive: true });
  NodeFS.writeFileSync(file, contents);
  return file;
};

beforeEach(() => {
  temp = NodeFS.mkdtempSync(NodePath.join(NodeOS.tmpdir(), "native-installer-"));
  write("built/ortres-desktop.exe", program(0x8664));
  write("built/ortres-launcher.exe", program(0x8664));
  write("built/ortresd.exe", program(0x8664));
  write("t3/t3.exe", program(0x8664));
  write("t3/client/index.html", "<html>");
  write(`t3/${CURSOR_SDK}`, "{}");
  write("helpers/m3-agent-host.exe", program(0x8664));
  write("helpers/t3-acp-mcp-bridge.exe", program(0x8664));
  write("helpers/t3-resource-monitor.exe", program(0x8664));
  write("helpers/js-helper/ortres-js-helper.mjs", "");
  for (const name of ["sdk", "sdk-win32-x64"]) {
    write(`helpers/js-helper/node_modules/@cursor/${name}/package.json`, "{}");
  }
  for (const name of [
    "transcribe-cpp/package.json",
    "@transcribe-cpp/win32-x64-cpu-vulkan/transcribe.dll",
    "@koromix/koffi-win32-x64/package.json",
  ]) {
    write(`helpers/js-helper/node_modules/${name}`, "{}");
  }
});
afterEach(() => NodeFS.rmSync(temp, { recursive: true, force: true }));

const stage = (folder = NodePath.join(temp, "out/package"), withoutNode = false) => {
  stagePackage({
    folder,
    inputs: {
      desktopDir: NodePath.join(temp, "built"),
      ortresd: NodePath.join(temp, "built/ortresd.exe"),
      serverDir: withoutNode
        ? { webApp: NodePath.join(temp, "t3/client") }
        : NodePath.join(temp, "t3"),
      helpersDir: NodePath.join(temp, "helpers"),
    },
    package: {
      version: "1.2.3",
      arch: "x64",
      updates: null,
      ...(withoutNode ? { withoutNode } : {}),
    },
    ortresdVersion: "0.1.0",
  });
  writeFileList(folder);
  return folder;
};

describe("the native app's package", () => {
  it("holds every part, and lists what it holds", () => {
    const folder = stage();
    expect(checkPackage(folder)).toEqual([]);
    const listed = JSON.parse(NodeFS.readFileSync(NodePath.join(folder, FILES_FILE), "utf8"));
    expect(listed.map((file: { path: string }) => file.path)).toEqual([
      "acp-mcp-bridge/t3-acp-mcp-bridge.exe",
      "agent-host/m3-agent-host.exe",
      "ortres-desktop.exe",
      "ortres-launcher.exe",
      PACKAGE_FILE,
      "ortresd/ortresd-version.json",
      "ortresd/ortresd.exe",
      "server/client/index.html",
      `server/${CURSOR_SDK}`,
      "server/t3.exe",
    ]);
    expect(signableFiles(folder)).toHaveLength(6);
  });

  it("can leave the Node server out, but not the web app", () => {
    const folder = stage(undefined, true);
    expect(checkPackage(folder)).toEqual([]);
    expect(NodeFS.readdirSync(NodePath.join(folder, "server"))).toEqual(["client"]);
    const sampler = "resource-monitor/t3-resource-monitor.exe";
    expect(NodeFS.existsSync(NodePath.join(folder, sampler))).toBe(true);
    NodeFS.rmSync(NodePath.join(folder, sampler));
    expect(checkPackage(folder)).toContain(`${sampler} is missing or not a program, not x64`);
    const jsHelper = "ortresd/ortres-js-helper.mjs";
    NodeFS.rmSync(NodePath.join(folder, jsHelper));
    expect(checkPackage(folder)).toContain(`${jsHelper} is missing`);

    write("t3/client/node.exe", program(0x8664));
    NodeFS.rmSync(NodePath.join(temp, "t3/client/index.html"));
    expect(checkPackage(stage(undefined, true))).toEqual([
      "server/client/index.html is missing",
      "server/client/node.exe belongs to Node",
    ]);
  });

  it("replaces its own earlier stage, and no other folder", () => {
    const folder = stage();
    NodeFS.writeFileSync(NodePath.join(folder, "stale.txt"), "");
    stage();
    expect(checkPackage(folder)).toEqual([]);

    const other = NodePath.dirname(write("other/notes.txt", "mine"));
    expect(() => stage(other)).toThrow("holds other files");
    expect(NodeFS.readdirSync(other)).toEqual(["notes.txt"]);
  });

  it("names each file that is damaged, missing, foreign or not listed", () => {
    const folder = stage();
    NodeFS.writeFileSync(NodePath.join(folder, "server/client/index.html"), "<htmk>");
    NodeFS.rmSync(NodePath.join(folder, "ortresd/ortresd-version.json"));
    NodeFS.writeFileSync(NodePath.join(folder, "ortres-launcher.exe"), program(0xaa64));
    NodeFS.writeFileSync(NodePath.join(folder, "extra.txt"), "");
    expect(checkPackage(folder)).toEqual([
      "ortres-launcher.exe is arm64, not x64",
      "ortres-launcher.exe is damaged",
      "ortresd/ortresd-version.json is missing",
      "server/client/index.html is damaged",
      "extra.txt is not listed",
    ]);
  });

  it("refuses Electron's files and paths Windows cannot install", () => {
    const long = `${"d/".repeat(LONGEST_PATH / 2)}f`;
    write("t3/resources/app.asar", "");
    write(`t3/${long}`, "");
    expect(checkPackage(stage())).toEqual([
      `server/${long} is too long to install`,
      "server/resources/app.asar belongs to Electron",
    ]);
  });

  it("needs the Cursor SDK's own programs", () => {
    NodeFS.rmSync(NodePath.join(temp, "t3", CURSOR_SDK));
    expect(checkPackage(stage())).toEqual([`server/${CURSOR_SDK} is missing`]);
  });

  it("does not start without a part", () => {
    NodeFS.rmSync(NodePath.join(temp, "built/ortresd.exe"));
    expect(() => stage()).toThrow("Build it first");
    expect(NodeFS.existsSync(NodePath.join(temp, "out"))).toBe(false);
  });
});

describe("the native app's feed", () => {
  it("describes the installer, and notices another one", () => {
    const folder = NodePath.join(temp, "release");
    const installer = write("release/Ortres-Native-1.2.3-x64.exe", "installer");
    const releaseDate = "2026-12-29T00:00:00.000Z";
    const feed = writeFeed({ folder, version: "1.2.3", arch: "x64", releaseDate });
    expect(NodePath.basename(feed)).toBe("native-latest.yml");
    const manifest = parseUpdateManifest(NodeFS.readFileSync(feed, "utf8"), feed, "Windows");
    expect(manifest).toMatchObject({ version: "1.2.3", releaseDate });
    expect(manifest.files).toHaveLength(1);
    expect(checkFeed(folder, manifest.files)).toEqual([]);

    NodeFS.writeFileSync(installer, "installes");
    expect(checkFeed(folder, manifest.files)).toEqual([
      "Ortres-Native-1.2.3-x64.exe is not the file the feed describes",
    ]);
  });

  it("needs a signed build and a safe address", () => {
    const source = { feed: "https://updates.example/native/", publisher: "Example", signed: true };
    expect(resolveUpdateSource(source)).toEqual({
      feed: "https://updates.example/native",
      publisher: "Example",
    });
    expect(resolveUpdateSource({ ...source, feed: undefined, signed: false })).toBeNull();
    expect(resolveUpdateSource({ ...source, feed: "http://localhost:3000" })).not.toBeNull();
    expect(() => resolveUpdateSource({ ...source, signed: false })).toThrow("signed");
    expect(() => resolveUpdateSource({ ...source, publisher: " " })).toThrow("publisher");
    expect(() => resolveUpdateSource({ ...source, feed: "http://updates.example" })).toThrow(
      "https",
    );
  });

  it("names versions as the app reads them", () => {
    expect(["1.2.3", "1.2.3-beta.1", "0.4.0-nightly.20261229.12"].every(isNativeVersion)).toBe(
      true,
    );
    expect(
      ["1.2", "v1.2.3", "1.2.3-", "1.2.3-..", "1.2.3+a", "1.2.3/.."].some(isNativeVersion),
    ).toBe(false);
    expect(nativeFeedName("0.4.0-nightly.20261229.12")).toBe("native-nightly.yml");
    expect(nativeInstallerName("1.2.3", "arm64")).toBe("Ortres-Native-1.2.3-arm64.exe");
    expect(numericVersion("1.2.3-beta.1")).toBe("1.2.3.0");
  });
});

describe("the parts written in other languages", () => {
  const installer = readSource("rust/crates/ortres-desktop/packaging/installer.nsi");
  const root = readSource("rust/crates/ortres-desktop/src/update/root.rs");

  it("agree on the files in an installed copy", () => {
    expect(installer).toContain('!define MARKER "ortres-native.marker"');
    expect(root).toContain('const MARKER: &str = "ortres-native.marker"');
    expect(root).toContain(`const LAUNCHER: &str = "${NATIVE_APP.productName}.exe"`);
    for (const { program: path } of NATIVE_PARTS) {
      expect(root, path).toContain(`"${path}"`);
      expect(installer, path).toContain(`"\${FOLDER}" "${path.replaceAll("/", "\\")}"`);
    }
    for (const file of ["state.json", "state.lock", "updater.lock", "started-", "downloads"]) {
      expect(root, file).toContain(`"${file}`);
      expect(installer, file).toContain(`"$INSTDIR\\${file}`);
    }
  });

  it("agree on where the app finds its servers", () => {
    const servers = readSource("rust/crates/ortres-desktop/src/local_server/mod.rs");
    const name = (path: string) => NodePath.posix.basename(path, ".exe");
    for (const { program: path, onlyWithoutNode } of NATIVE_PARTS) {
      // ortresd finds the last one itself, beside its own folder.
      if (path === "ortres-desktop.exe" || onlyWithoutNode) continue;
      expect(servers, path).toContain(`"${name(path)}")`);
      const folder = NodePath.posix.dirname(path);
      if (folder !== ".") expect(servers, path).toContain(`self.0.join("${folder}")`);
    }
    expect(servers).toContain('"ortresd/ortresd-version.json"');
  });

  it("share no name with the Electron app and close no program", () => {
    const electron = readSource("scripts/build-desktop-artifact.ts");
    expect(electron).not.toContain(`"${NATIVE_APP.id}"`);
    expect(electron).not.toContain(`"${NATIVE_APP.productName}"`);
    expect(installer).not.toMatch(/taskkill|Stop-Process|TerminateProcess|KillProc|\bortres:/i);
    expect(installer).not.toMatch(/RMDir \/r "\$INSTDIR"/);
  });
});
