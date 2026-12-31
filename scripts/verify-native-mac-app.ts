// @effect-diagnostics nodeBuiltinImport:off globalConsole:off
// Checks what build-native-mac-app.ts wrote, on a Mac:
//
//   node scripts/verify-native-mac-app.ts --output-dir release/native
//
// It mounts nothing into the Finder and installs nothing.
import * as NodeAssert from "node:assert/strict";
import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";
import * as NodeUtil from "node:util";

import { checkMacApp, MAC_APP_NAME, nestedCode } from "./lib/native-mac-app.ts";

const { values } = NodeUtil.parseArgs({
  options: { "output-dir": { type: "string", default: "release/native" } },
});
const outputDir = NodePath.resolve(values["output-dir"]);
const bundle = NodePath.join(outputDir, MAC_APP_NAME);
const run = (program: string, args: ReadonlyArray<string>) =>
  NodeChildProcess.execFileSync(program, args, { stdio: "inherit" });

NodeAssert.deepEqual(checkMacApp(bundle), []);
run("plutil", ["-lint", NodePath.join(bundle, "Contents/Info.plist")]);
// --deep checks nested bundles only; the programs in Resources are checked one by one.
for (const code of nestedCode(bundle)) run("codesign", ["--verify", "--strict", code]);
run("codesign", ["--verify", "--deep", "--strict", "--verbose=2", bundle]);

const images = NodeFS.readdirSync(outputDir).filter((name) => name.endsWith(".dmg"));
NodeAssert.ok(images.length > 0, `There is no .dmg in ${outputDir}.`);
for (const name of images) run("hdiutil", ["verify", "-quiet", NodePath.join(outputDir, name)]);
console.log(`${bundle} and ${images.join(", ")} are complete and signed.`);
