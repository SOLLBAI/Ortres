// @effect-diagnostics nodeBuiltinImport:off -- the code under test works on plain files.
import * as NodeFS from "node:fs";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import Plist from "plist";
import { afterEach, beforeEach, describe, expect, it } from "vite-plus/test";

import { LICENSE_FILES } from "./lib/native-licenses.ts";
import {
  checkMacApp,
  MAC_HELPERS,
  MAC_USAGE_TEXTS,
  machArchs,
  renderEntitlements,
  renderInfoPlist,
  signingCommands,
  stageMacApp,
} from "./lib/native-mac-app.ts";

const REPO_ROOT = NodePath.join(import.meta.dirname, "..");
const ARM64 = 0x0100000c;
const X64 = 0x01000007;

/** The smallest file that says which machine it is for. */
function program(cpu: number): Buffer {
  const bytes = Buffer.alloc(32);
  bytes.writeUInt32LE(0xfeedfacf, 0);
  bytes.writeUInt32LE(cpu, 4);
  return bytes;
}

let temp: string;
const write = (path: string, contents: string | Buffer) => {
  const file = NodePath.join(temp, path);
  NodeFS.mkdirSync(NodePath.dirname(file), { recursive: true });
  NodeFS.writeFileSync(file, contents);
  return file;
};

beforeEach(() => {
  temp = NodeFS.mkdtempSync(NodePath.join(NodeOS.tmpdir(), "native-mac-app-"));
  for (const path of [
    "built/ortres-app",
    "built/ortresd",
    "helpers/m3-agent-host",
    "helpers/t3-acp-mcp-bridge",
    "helpers/t3-resource-monitor",
  ]) {
    write(path, program(ARM64));
  }
  write("built/icon.icns", "icns");
  write("web/index.html", "<html>");
  for (const name of LICENSE_FILES) write(`licenses/${name}`, name);
  write("helpers/js-helper/ortres-js-helper.mjs", "");
  write("helpers/js-helper/node_modules/@koromix/koffi-darwin-arm64/koffi.node", program(ARM64));
  for (const name of [
    "@cursor/sdk",
    "@cursor/sdk-darwin-arm64",
    "transcribe-cpp",
    "@transcribe-cpp/darwin-arm64-metal",
    "@koromix/koffi-darwin-arm64",
  ]) {
    write(`helpers/js-helper/node_modules/${name}/package.json`, "{}");
  }
});
afterEach(() => NodeFS.rmSync(temp, { recursive: true, force: true }));

const stage = (bundle = NodePath.join(temp, "out/Ortres Native.app")) => {
  stageMacApp({
    bundle,
    inputs: {
      app: NodePath.join(temp, "built/ortres-app"),
      ortresd: NodePath.join(temp, "built/ortresd"),
      webAppDir: NodePath.join(temp, "web"),
      helpersDir: NodePath.join(temp, "helpers"),
      icon: NodePath.join(temp, "built/icon.icns"),
      licensesDir: NodePath.join(temp, "licenses"),
    },
    version: "1.2.3-beta.1",
    arch: "arm64",
    ortresdVersion: "0.1.0",
  });
  return bundle;
};

const relative = (bundle: string, path: string) =>
  NodePath.relative(bundle, path).replaceAll("\\", "/");

describe("Ortres Native.app", () => {
  it("has the Windows package's helpers, under the same paths", () => {
    expect(MAC_HELPERS).toEqual([
      "ortresd/ortresd",
      "agent-host/m3-agent-host",
      "acp-mcp-bridge/t3-acp-mcp-bridge",
      "resource-monitor/t3-resource-monitor",
    ]);
  });

  it("says who it is and what it asks for", () => {
    expect(Plist.parse(renderInfoPlist("1.2.3-beta.1"))).toEqual({
      CFBundleDevelopmentRegion: "en",
      CFBundleDisplayName: "Ortres Native",
      CFBundleExecutable: "ortres-app",
      CFBundleIconFile: "icon.icns",
      CFBundleIdentifier: "com.sollbai.ortres.native",
      CFBundleInfoDictionaryVersion: "6.0",
      CFBundleName: "Ortres Native",
      CFBundlePackageType: "APPL",
      CFBundleShortVersionString: "1.2.3",
      CFBundleVersion: "1.2.3",
      LSApplicationCategoryType: "public.app-category.developer-tools",
      LSMinimumSystemVersion: "13.0",
      NSHighResolutionCapable: true,
      ...MAC_USAGE_TEXTS,
    });
    expect(Plist.parse(renderEntitlements())).toEqual({
      "com.apple.security.device.audio-input": true,
    });
  });

  it("uses the Electron app's words", () => {
    const electron = NodeFS.readFileSync(
      NodePath.join(REPO_ROOT, "scripts/build-desktop-artifact.ts"),
      "utf8",
    );
    for (const text of Object.values(MAC_USAGE_TEXTS)) expect(electron).toContain(`"${text}"`);
  });

  it("holds every part, with data only in Resources", () => {
    const bundle = stage();
    expect(checkMacApp(bundle)).toEqual([]);
    expect(NodeFS.readdirSync(NodePath.join(bundle, "Contents")).toSorted()).toEqual([
      "Info.plist",
      "MacOS",
      "Resources",
    ]);
    expect(NodeFS.readdirSync(NodePath.join(bundle, "Contents/MacOS"))).toEqual(["ortres-app"]);
  });

  it("refuses a missing part, another machine, and Node", () => {
    write("helpers/t3-resource-monitor", program(X64));
    write("web/node", "");
    NodeFS.rmSync(NodePath.join(temp, "web/index.html"));
    expect(checkMacApp(stage())).toEqual([
      "Contents/Resources/resource-monitor/t3-resource-monitor is x64, not arm64",
      "Contents/Resources/server/client/index.html is missing",
      "Contents/Resources/server/client/node belongs to Node",
    ]);
    NodeFS.rmSync(NodePath.join(temp, "built/ortresd"));
    expect(() => stage()).toThrow("Build it first");
  });

  it("replaces its own earlier stage, and no other folder", () => {
    const bundle = stage();
    NodeFS.writeFileSync(NodePath.join(bundle, "stale.txt"), "");
    stage();
    expect(NodeFS.existsSync(NodePath.join(bundle, "stale.txt"))).toBe(false);
    const other = NodePath.dirname(write("other/notes.txt", "mine"));
    expect(() => stage(other)).toThrow("holds other files");
  });

  it("reads which machines a file is for", () => {
    const universal = Buffer.alloc(48);
    universal.writeUInt32BE(0xcafebabe, 0);
    universal.writeUInt32BE(2, 4);
    universal.writeUInt32BE(X64, 8);
    universal.writeUInt32BE(ARM64, 28);
    expect(machArchs(write("universal", universal))).toEqual(["x64", "arm64"]);
    expect(machArchs(write("text", "#!/bin/sh\n"))).toBeUndefined();
  });

  it("signs the code inside first, deepest first, and the app last", () => {
    const bundle = stage();
    const commands = signingCommands({ bundle, identity: "-", entitlements: "e.plist" });
    expect(commands.map((args) => relative(bundle, args.at(-1) ?? ""))).toEqual([
      "Contents/Resources/ortresd/node_modules/@koromix/koffi-darwin-arm64/koffi.node",
      "Contents/Resources/acp-mcp-bridge/t3-acp-mcp-bridge",
      "Contents/Resources/agent-host/m3-agent-host",
      "Contents/Resources/ortresd/ortresd",
      "Contents/Resources/resource-monitor/t3-resource-monitor",
      "",
    ]);
    expect(commands[0]?.slice(0, -1)).toEqual([
      "--force",
      "--sign",
      "-",
      "--options",
      "runtime",
      "--timestamp=none",
      "--entitlements",
      "e.plist",
    ]);
    const [signed] = signingCommands({ bundle, identity: "Developer ID", entitlements: "e" });
    expect(signed).toContain("--timestamp");
  });
});
