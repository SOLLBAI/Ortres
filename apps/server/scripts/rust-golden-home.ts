// @effect-diagnostics nodeBuiltinImport:off processEnv:off - Runs before the server's modules load, with no Effect runtime.
import * as NodeFS from "node:fs";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";

import { closeWorld } from "../../../rust/tools/scenarios/closed-world.mjs";

/**
 * A recorder imports this first. Whatever resolves a home folder in this process, or in one it
 * starts, then finds this temporary one instead of that of the person who runs the recorder.
 */
export const goldenHome = NodeFS.realpathSync(
  NodeFS.mkdtempSync(NodePath.join(NodeOS.tmpdir(), "ortres-golden-")),
);

const userHome = NodePath.join(goldenHome, "user");
NodeFS.mkdirSync(userHome);
// It also drops the variables of a running Ortres, and fails a recorder that asks for another host.
closeWorld({ folder: goldenHome, user: userHome });
process.env.ORTRES_HOME = NodePath.join(goldenHome, "ortres-home");
process.env.T3CODE_HOME = process.env.ORTRES_HOME;
process.on("exit", () => NodeFS.rmSync(goldenHome, { recursive: true, force: true }));

/** Call it with a resolved folder before anything makes that folder. */
export const requireGoldenPath = (path: string): string => {
  const relative = NodePath.relative(goldenHome, NodePath.resolve(path));
  if (
    relative === ".." ||
    relative.startsWith(`..${NodePath.sep}`) ||
    NodePath.isAbsolute(relative)
  ) {
    throw new Error(`Outside the temporary home: ${path}`);
  }
  return path;
};

requireGoldenPath(NodeOS.homedir());
