// Runs a command of Node's `t3` with no way to an account or another host, for a recording that is
// made against a running server: node rust/tools/scenarios/closed-server.mjs --base-dir DIR ...
import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";

import { closeWorld } from "./closed-world.mjs";

const args = process.argv.slice(2);
const at = args.indexOf("--base-dir");
const temporary = NodeFS.realpathSync.native(NodeOS.tmpdir());
const base = at === -1 || args[at + 1] === undefined ? undefined : NodePath.resolve(args[at + 1]);
const isTemporary =
  base !== undefined &&
  NodeFS.existsSync(base) &&
  NodeFS.realpathSync.native(base).startsWith(`${temporary}${NodePath.sep}`);
if (!isTemporary) throw new Error("--base-dir must be an existing folder in the temporary one");

closeWorld({ identity: true });
const entry = NodePath.resolve(import.meta.dirname, "../../../apps/server/src/bin.ts");
const child = NodeChildProcess.spawn(process.execPath, [entry, ...args], { stdio: "inherit" });
for (const signal of ["SIGINT", "SIGTERM"]) process.on(signal, () => child.kill(signal));
child.once("exit", (code) => process.exit(code ?? 1));
